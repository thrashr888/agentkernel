
# Security Profiles

agentkernel provides three security profiles that control sandbox permissions.

## Profile Comparison

| Setting | permissive | moderate | restrictive |
|---------|------------|----------|-------------|
| Network access | Yes | Yes | No |
| Mount current directory | Yes | No | No |
| Mount home directory | Yes | No | No |
| Pass environment variables | Yes | No | No |
| Read-only filesystem | No | No | Yes |

### permissive

Full access for trusted workloads — local development, your own code, integration testing.

```toml
[security]
profile = "permissive"
```

### moderate (default)

Balanced security — AI agents, untrusted code with network needs, most workflows.

```toml
[security]
profile = "moderate"
```

### restrictive

Disables network and host directory mounts and requests a read-only filesystem. Enforcement depends on the backend; a profile alone does not establish regulatory compliance.

```toml
[security]
profile = "restrictive"
```

### Overriding Settings

Start with a profile and override individual settings:

```toml
[security]
profile = "moderate"
mount_cwd = true    # Override: enable mounting current directory
```

```bash
agentkernel run --profile restrictive python3 -c "print(1 + 1)"
```

## Environment Variable Passthrough

When `pass_env = true` (permissive profile), these variables are passed through: `PATH`, `HOME`, `USER`, `LANG`, `LC_ALL`, `TERM`.

For API keys, use the [secrets system](../features/secrets.md) instead of environment variables:

```bash
agentkernel sandbox create my-agent --secret OPENAI_API_KEY:api.openai.com          # best
agentkernel sandbox create my-agent --secret-file OPENAI_API_KEY --placeholder-secrets  # good
agentkernel sandbox create my-agent --secret-file OPENAI_API_KEY                     # acceptable
```

A process can read credentials passed in its environment; other processes may also read them when OS permissions allow. Avoid passing a real key when host-side proxy injection is suitable.

## Domain Filtering

Domain rules are enforced by the host-side secret proxy, which runs for sandboxes with `--secret` bindings, placeholder secrets or model governance. Blocked requests get a `403` whose body says why. The rules only cover traffic sent through the proxy (`HTTP_PROXY`/`HTTPS_PROXY`); a program that opens its own connections is not filtered, so use `network = false` when a sandbox must not reach anything. Without rules the proxy forwards to any host, as before. Hosts with a `--secret` binding are always allowed.

Whatever the rules, the proxy resolves each name once, refuses loopback, link-local, cloud metadata and the host's own interface addresses, and dials the address it checked. On Docker and Podman, a sandbox with a secret also can't connect to the host directly: firewall rules in its network namespace leave only the proxy port and DNS open on host addresses, and block link-local metadata. List an IP literal in `allow` (for example `"127.0.0.1"`) to let a sandbox reach that local address on purpose.

```toml
[security.domains]
allow = ["api.anthropic.com", "*.github.com", "pypi.org"]
allowlist_only = true

# Or blocklist mode
block = ["evil.com", "*.malware.net"]
allowlist_only = false  # default
```

| Setting | Description |
|---------|-------------|
| `allow` | Allowed domains (supports `*.domain.com` wildcards) |
| `block` | Blocked domains (supports `*.domain.com` wildcards) |
| `allowlist_only` | If true, only `allow` list domains are permitted |

## Command Filtering

Command filtering is **enforced at runtime**. Blocked commands are rejected and logged as `PolicyViolation` audit events.

```toml
[security.commands]
allow = ["python3", "pip", "git", "node", "npm"]
allowlist_only = true

# Or blocklist mode
block = ["curl", "wget", "nc", "ncat", "ssh", "scp"]
allowlist_only = false  # default
```

## Seccomp Profiles

Restrict which system calls a process can make.

```toml
[security]
seccomp = "moderate"  # or path to custom profile JSON
```

| Profile | Description |
|---------|-------------|
| `default` | Allow most syscalls, block dangerous ones (mount, reboot) |
| `moderate` | Block dangerous syscalls + ptrace |
| `restrictive` | Allowlist-only with minimal syscalls |
| `ai-agent` | Optimized for AI coding agents (file/network/process) |

Each security profile automatically uses a matching seccomp profile. AI agent compatibility modes (Claude, Codex, Gemini) use `ai-agent`.

Custom profiles follow the [Docker seccomp profile format](https://docs.docker.com/engine/security/seccomp/). Built-in profiles are searched in `./images/seccomp/`, `<executable-dir>/seccomp/`, and `/usr/share/agentkernel/seccomp/`.

## Config Validation

agentkernel validates security config at startup and warns about:

- Domain rules with network disabled (no effect)
- Conflicting domain lists (block takes precedence)
- Unenforceable domain rules (runtime enforcement not yet available)
