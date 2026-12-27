//! Keep Docker/Podman sandboxes from reaching the host directly.
//!
//! The secret proxy refuses to dial host-local addresses (see
//! [`crate::egress`]), but a container can also open its own connection to
//! the host: the bridge gateway (`172.17.0.1` on Linux), Docker Desktop's
//! `host.docker.internal`, or the host's LAN address. Any service bound to
//! `0.0.0.0` on the host answers there.
//!
//! For a sandbox with a secret proxy, a short-lived helper container joins
//! the sandbox's network namespace with `NET_ADMIN` and installs firewall
//! rules there: the proxy port is allowed, DNS is allowed, and every other
//! connection to a host address or link-local (cloud metadata) is rejected.
//! The sandbox itself never gets `NET_ADMIN`, so it cannot remove the rules.
//! IP literals in `[security.domains].allow` are let through, the same
//! exemption the proxy makes.

use anyhow::{Context, Result, bail};
use std::net::IpAddr;
use std::process::Stdio;
use std::time::Duration;

/// Local image with iptables, built once from Alpine.
pub const HELPER_IMAGE: &str = "agentkernel-hostguard:1";
const HELPER_DOCKERFILE: &str = "FROM alpine:3.20\nRUN apk add --no-cache iptables ip6tables\n";

/// Shell script run inside the helper. Inputs come from env vars:
/// PROXY_HOST, PROXY_PORT, HOST_ADDRS, ALLOW (space-separated).
const GUARD_SCRIPT: &str = r#"set -eu
ipt() { iptables-nft "$@" 2>/dev/null || iptables-legacy "$@" 2>/dev/null || iptables "$@"; }
ip6t() { ip6tables-nft "$@" 2>/dev/null || ip6tables-legacy "$@" 2>/dev/null || ip6tables "$@"; }
resolve() { getent ahosts "$1" 2>/dev/null | awk '{print $1}' | sort -u; }

proxy_ips="$(resolve "$PROXY_HOST")"
[ -n "$proxy_ips" ] || { echo "cannot resolve $PROXY_HOST" >&2; exit 1; }
gateway="$(ip route 2>/dev/null | awk '/^default/ {print $3; exit}')"
gateway6="$(ip -6 route 2>/dev/null | awk '/^default/ {print $3; exit}')"
named=""
for n in host.docker.internal gateway.docker.internal host.containers.internal host.internal; do
  named="$named $(resolve "$n")"
done
block="$proxy_ips $gateway $gateway6 $named $HOST_ADDRS"

setup() { # $1 = command, $2 = family (4|6)
  cmd=$1
  $cmd -N AK_HOSTGUARD 2>/dev/null || $cmd -F AK_HOSTGUARD
  $cmd -C OUTPUT -j AK_HOSTGUARD 2>/dev/null || $cmd -I OUTPUT 1 -j AK_HOSTGUARD
  $cmd -A AK_HOSTGUARD -m conntrack --ctstate ESTABLISHED,RELATED -j RETURN 2>/dev/null || true
  for ip in $proxy_ips; do
    case "$ip" in *:*) [ "$2" = 6 ] || continue ;; *) [ "$2" = 4 ] || continue ;; esac
    $cmd -A AK_HOSTGUARD -p tcp -d "$ip" --dport "$PROXY_PORT" -j RETURN
  done
  for ip in $ALLOW; do
    case "$ip" in *:*) [ "$2" = 6 ] || continue ;; *) [ "$2" = 4 ] || continue ;; esac
    $cmd -A AK_HOSTGUARD -d "$ip" -j RETURN
  done
  for ip in $block; do
    case "$ip" in *:*) [ "$2" = 6 ] || continue ;; *) [ "$2" = 4 ] || continue ;; esac
    $cmd -A AK_HOSTGUARD -d "$ip" -p udp --dport 53 -j RETURN
    $cmd -A AK_HOSTGUARD -d "$ip" -p tcp --dport 53 -j RETURN
    $cmd -A AK_HOSTGUARD -d "$ip" -j REJECT
  done
  if [ "$2" = 4 ]; then
    $cmd -A AK_HOSTGUARD -d 169.254.0.0/16 -j REJECT
  else
    $cmd -A AK_HOSTGUARD -d fe80::/10 -j REJECT
    $cmd -A AK_HOSTGUARD -d fd00:ec2::/32 -j REJECT
  fi
}
setup ipt 4
setup ip6t 6 2>/dev/null || true
echo "blocked: $(echo $block | tr ' ' '\n' | sort -u | tr '\n' ' ')"
"#;

async fn run(cli: &str, args: &[&str], stdin: Option<&str>, timeout: Duration) -> Result<String> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(cli)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("failed to run {cli}"))?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(input.as_bytes()).await?;
    }
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| anyhow::anyhow!("{cli} {} timed out", args.first().unwrap_or(&"")))??;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn ensure_helper_image(cli: &str) -> Result<()> {
    if run(
        cli,
        &["image", "inspect", HELPER_IMAGE],
        None,
        Duration::from_secs(15),
    )
    .await
    .is_ok()
    {
        return Ok(());
    }
    run(
        cli,
        &["build", "-q", "-t", HELPER_IMAGE, "-"],
        Some(HELPER_DOCKERFILE),
        Duration::from_secs(300),
    )
    .await
    .context("could not build the host guard helper image")?;
    Ok(())
}

/// Host addresses a container could reach the host on, other than the
/// bridge gateway and Docker's host names, which the script finds itself.
pub fn host_addresses() -> Vec<IpAddr> {
    crate::egress::HostAddrs::current()
        .addrs()
        .iter()
        .copied()
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .filter(|ip| match ip {
            // IPv6 link-local addresses need a zone; the fe80::/10 rule
            // covers them.
            IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
            IpAddr::V4(_) => true,
        })
        .collect()
}

/// IP literals among allowed hosts.
pub fn allowed_literals(allowed_hosts: &[String]) -> Vec<IpAddr> {
    allowed_hosts
        .iter()
        .filter_map(|h| {
            h.trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .ok()
        })
        .collect()
}

fn join(ips: &[IpAddr]) -> String {
    ips.iter()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Install the host guard in a running container's network namespace.
///
/// `proxy_host` is the name or address the sandbox uses for the proxy
/// (`host.docker.internal` on macOS, the bridge gateway on Linux).
/// Returns the helper's summary line.
pub async fn guard_container(
    cli: &str,
    container: &str,
    proxy_host: &str,
    proxy_port: u16,
    allow: &[IpAddr],
) -> Result<String> {
    ensure_helper_image(cli).await?;
    let network = format!("container:{container}");
    let env_proxy_host = format!("PROXY_HOST={proxy_host}");
    let env_proxy_port = format!("PROXY_PORT={proxy_port}");
    let env_host_addrs = format!("HOST_ADDRS={}", join(&host_addresses()));
    let env_allow = format!("ALLOW={}", join(allow));
    run(
        cli,
        &[
            "run",
            "--rm",
            "--network",
            &network,
            "--cap-drop",
            "ALL",
            "--cap-add",
            "NET_ADMIN",
            "--cap-add",
            "NET_RAW",
            "-e",
            &env_proxy_host,
            "-e",
            &env_proxy_port,
            "-e",
            &env_host_addrs,
            "-e",
            &env_allow,
            HELPER_IMAGE,
            "sh",
            "-c",
            GUARD_SCRIPT,
        ],
        None,
        Duration::from_secs(60),
    )
    .await
    .context("could not install host guard rules")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_literals_keeps_only_ips() {
        let allowed = vec![
            "api.openai.com".to_string(),
            "127.0.0.1".to_string(),
            "[::1]".to_string(),
            "*.github.com".to_string(),
        ];
        assert_eq!(
            allowed_literals(&allowed),
            vec![
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                "::1".parse().unwrap()
            ]
        );
    }

    #[test]
    fn host_addresses_skip_loopback() {
        assert!(host_addresses().iter().all(|ip| !ip.is_loopback()));
    }

    #[test]
    fn script_is_posix_sh() {
        // Parse the script with sh -n so a syntax slip fails here, not in a
        // user's sandbox.
        let status = std::process::Command::new("sh")
            .args(["-n", "-c", GUARD_SCRIPT])
            .status()
            .unwrap();
        assert!(status.success());
    }
}
