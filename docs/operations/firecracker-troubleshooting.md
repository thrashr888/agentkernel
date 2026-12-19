# Firecracker troubleshooting

## Symptoms

- `agentkernel sandbox create <name> -B firecracker` records the sandbox (it
  appears in `sandbox list` as `stopped`), but `sandbox start <name>` fails with:

  ```
  500 Internal Server Error: {"success":false,"error":"Sandbox '<name>' not found"}
  ```

- The Docker backend is unaffected: its create → start → exec → remove
  lifecycle works normally.
- The error is misleading: the sandbox record exists. What is missing is the
  runtime that can start it, or the server is too old to understand the CLI.

## Cause 1: the VM pool daemon is not running

Firecracker starts go through the pool daemon (`agentkernel daemon`). If the
daemon is dead, the API server cannot resolve the sandbox to a VM and reports
it as not found. agentkernel does not install a service to supervise the
daemon, so it can die silently while the API server keeps serving. A
leftover `daemon.sock` with no listener is the usual sign.

Diagnose:

```
agentkernel daemon status
ss -x | grep daemon.sock   # 0 listeners means the socket file is stale
```

Fix:

```
rm -f ~/.agentkernel/daemon.sock   # only if nothing is listening on it
nohup agentkernel daemon start > ~/.agentkernel/daemon.log 2>&1 &
agentkernel daemon status          # expect: running, pool warm
```

Note: `agentkernel daemon start -b` (background mode) is not implemented
yet. It exits with "Background mode not yet implemented. Run in foreground
for now." Until it is, run the daemon in the foreground under `nohup` or a
service manager.

## Cause 2: the API server is running a deleted binary

If the API server process predates a rebuild of the `agentkernel` binary, it
keeps running the old (deleted) build while the CLI is new. The two disagree
about sandbox state, and start fails even with the daemon up.

Diagnose:

```
ls -l /proc/<server-pid>/exe
# ... -> /usr/local/bin/agentkernel (deleted)   a "(deleted)" suffix means stale
```

Fix: restart the server so it runs the current binary. If a service manager
runs it (for example a systemd unit with `Restart=always`), restart that
unit. Otherwise stop the old process and start `agentkernel serve` again.
Then confirm the new `/proc/<pid>/exe` link has no "(deleted)" suffix.

## Verify the fix

Run the full lifecycle with a disposable sandbox and confirm each step:

```
agentkernel sandbox create <probe> -B firecracker   # expect: created, then started
agentkernel exec <probe> echo hello-from-firecracker # expect: hello-from-firecracker
agentkernel sandbox remove <probe>                   # expect: removed
agentkernel sandbox list                            # expect: 0 probe sandboxes remain
```

Also confirm the restart did not disturb the existing registry: sandboxes
that existed before the fix should still be listed.

## Prevention

- After replacing the `agentkernel` binary, restart the API server. A version
  check between CLI and server would make this self-evident; until one exists,
  the `/proc/<pid>/exe` check above is the test.
- Run the pool daemon under a service manager (for example a systemd user
  unit) so it survives reboots. `nohup` survives a disconnect, not a reboot,
  so without a service this failure can recur silently.

## Guest cannot reach 127.0.0.1

Symptom: inside a Firecracker guest, `ping -c 1 127.0.0.1` fails with
`sendto: Network unreachable`, and `ip -o link show lo` prints `<LOOPBACK>`
without `UP`. The native KVM smoke gate reports this from its
`ip -o link show lo && ping -c 1 -W 1 127.0.0.1` check. The VM boots, exec
works and snapshots work; only loopback is missing.

This is not a TAP, bridge or host routing problem. The guest kernel leaves `lo`
down, and the rootfs is responsible for raising it. Current images do so twice:
`/init` runs `ip link set lo up` (busybox) before starting the agent, and the
guest agent sets `IFF_UP` on `lo` itself at startup, so even an image without
`ip` or `ifconfig` gets 127.0.0.1 (#215). A guest that still boots with `lo`
down is running a rootfs built before those fixes (early November 2026).

Two setup behaviours kept such images alive longer than expected. Setup reused
any existing `bin/agent` when building a rootfs, so a rebuild could bake in an
old agent. And setup never rebuilt a rootfs that already existed, so an old
`base.ext4` stayed in place across upgrades. Setup now stamps `bin/agent` and
each rootfs with the guest agent revision (`<file>.agent-revision`), rebuilds
the agent and any rootfs whose stamp is missing or different on
`agentkernel setup -y`, and Firecracker start warns when the base rootfs is
stale. A copy of an image made before the stamps existed carries no stamp, so
check it with the commands below.

Diagnose a rootfs image without booting or mounting it (`debugfs` from
e2fsprogs reads the file as an unprivileged user):

```
debugfs -R 'cat /init' base.ext4 2>/dev/null | grep -n 'lo up'
debugfs -R 'dump /usr/bin/agent /tmp/guest-agent' base.ext4 2>/dev/null
strings /tmp/guest-agent | grep -c 'Loopback interface lo was down'
```

A current image prints the `ip link set lo up` line and a count of 1. An old
image prints nothing and 0.

Fix: rebuild the rootfs with the current binary and install the new image
wherever the old one lived.

```
agentkernel setup -y --runtimes base
ls -l ~/.local/share/agentkernel/images/rootfs/base.ext4*
```

`--runtimes` skips the "already set up" short-circuit and rebuilds the named
runtimes, rebuilding the guest agent first when it is stale. If a copy of the
image lives elsewhere (for example a CI runner's asset directory), replace that
copy too and record its new sha256. Then run the smoke gate again; the
loopback check should pass before the snapshot and clone legs run.

## Read-only root filesystem

Fresh Firecracker starts honor `SandboxConfig.read_only` in both the guest's
`ro` kernel boot argument and the Firecracker root block device's `is_read_only`
setting. A read-only block device prevents guest root from making the root disk
writable by remounting it. Writable mode remains explicit and unchanged.

This does not supply writable scratch mounts or make every harness usable on a
read-only root. Prepare an appropriate guest image and test its startup behavior.
It also does not retrofit existing snapshots: full-state restore loads saved
block-device state and does not repeat fresh-boot configuration. Never treat a
previously writable snapshot as newly read-only because a setting was changed.

The opt-in `firecracker_read_only_root_rejects_write_and_remount` native KVM test
checks a writable positive control, then block-device read-only state, root write
denial and remount denial. Unit tests validate generated API configuration only;
passing them is not evidence that the native guest test has run.

The prepared ext4 image must have a clean journal before a read-only boot. An
image with `needs_recovery` may boot in writable mode yet fail to mount when the
block device correctly rejects writes. Check and repair a disposable copy of the
image offline; do not weaken the read-only policy to accommodate pending journal
replay, and do not repair a mounted or live image.

The separate opt-in `firecracker_snapshot_preserves_root_block_policy` native
gate pauses and restores both writable and read-only sources into new instances.
It checks that each restored block device retains its original policy, with
write/remount positive and negative controls. This verifies preservation, not
conversion: restoring a writable checkpoint does not make it read-only.
