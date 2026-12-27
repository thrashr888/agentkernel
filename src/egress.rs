//! Resolved-address check for the secret-injection proxy.
//!
//! The proxy runs on the host, so whatever it dials is dialed from the host.
//! Without a check, a sandbox could ask the proxy for `127.0.0.1:5432` or for
//! a name that resolves there, and reach services that listen only on the
//! host. Domain rules match by name, and whoever controls a name's DNS
//! controls where it points, so the check runs on the resolved address.
//!
//! The proxy resolves a name once, drops every address in the denied set,
//! and dials an address that passed. There is no second lookup, so DNS
//! rebinding between the check and the dial is not possible.
//!
//! The denied set follows the one in anthropics/sandbox-runtime: loopback,
//! unspecified, link-local, multicast, broadcast, cloud metadata endpoints
//! outside link-local, and every address on the host's own interfaces. IPv4
//! addresses carried inside IPv6 (mapped, compatible, NAT64 `64:ff9b::/96`,
//! 6to4 `2002::/16`) are judged by the IPv4 address they carry. Private LAN
//! ranges are not denied: an intranet host is a legitimate destination.
//!
//! An IP literal listed in the proxy's allowed hosts is exempt: listing
//! `127.0.0.1` is an explicit choice, and a name that resolves to that
//! literal grants nothing more.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Cloud instance-metadata and platform endpoints outside link-local.
const METADATA_V4: [Ipv4Addr; 3] = [
    Ipv4Addr::new(100, 100, 100, 200), // Alibaba Cloud
    Ipv4Addr::new(168, 63, 129, 16),   // Azure WireServer
    Ipv4Addr::new(192, 0, 0, 192),     // Oracle Cloud
];

fn is_metadata_v6(ip: &Ipv6Addr) -> bool {
    let s = ip.segments();
    // fd00:ec2::/32 (AWS)
    (s[0] == 0xfd00 && s[1] == 0x0ec2)
        // fd20:ce::254 (GCP)
        || *ip == Ipv6Addr::new(0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254)
        // fd00:c1::a9fe:a9fe (Oracle)
        || *ip == Ipv6Addr::new(0xfd00, 0xc1, 0, 0, 0, 0, 0xa9fe, 0xa9fe)
        // fd00:42::42 (Alibaba)
        || *ip == Ipv6Addr::new(0xfd00, 0x42, 0, 0, 0, 0, 0, 0x42)
}

/// The IPv4 address an IPv6 address carries, if any.
fn embedded_v4(ip: &Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return Some(v4);
    }
    let s = ip.segments();
    let tail = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
    // IPv4-compatible ::a.b.c.d (but not :: or ::1, judged as IPv6)
    if s[..6].iter().all(|&x| x == 0) && !ip.is_unspecified() && !ip.is_loopback() {
        return Some(tail);
    }
    // IPv4-translated ::ffff:0:a.b.c.d
    if s[..4].iter().all(|&x| x == 0) && s[4] == 0xffff && s[5] == 0 {
        return Some(tail);
    }
    // NAT64 well-known prefix 64:ff9b::/96
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|&x| x == 0) {
        return Some(tail);
    }
    // 6to4 2002:AABB:CCDD::/48
    if s[0] == 0x2002 {
        return Some(Ipv4Addr::new(
            (s[1] >> 8) as u8,
            s[1] as u8,
            (s[2] >> 8) as u8,
            s[2] as u8,
        ));
    }
    None
}

fn v4_class(ip: Ipv4Addr) -> Option<&'static str> {
    if ip.is_loopback() {
        Some("loopback")
    } else if ip.octets()[0] == 0 {
        Some("unspecified")
    } else if ip == Ipv4Addr::new(169, 254, 169, 254) || METADATA_V4.contains(&ip) {
        Some("cloud metadata")
    } else if ip.is_link_local() {
        Some("link-local")
    } else if ip.is_multicast() {
        Some("multicast")
    } else if ip.is_broadcast() {
        Some("broadcast")
    } else {
        None
    }
}

/// The class of a denied address, or `None` if the address may be dialed.
/// Does not include the host's own interface addresses; see [`HostAddrs`].
pub fn denied_class(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => v4_class(v4),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                Some("loopback")
            } else if v6.is_unspecified() {
                Some("unspecified")
            } else if is_metadata_v6(&v6) {
                Some("cloud metadata")
            } else if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                Some("link-local")
            } else if v6.is_multicast() {
                Some("multicast")
            } else if let Some(v4) = embedded_v4(&v6) {
                v4_class(v4)
            } else {
                None
            }
        }
    }
}

/// Addresses assigned to this host's own interfaces. A service bound to
/// `0.0.0.0` answers on the LAN address exactly as it does on loopback.
pub struct HostAddrs(Vec<IpAddr>);

impl HostAddrs {
    pub fn current() -> Self {
        Self(interface_addrs())
    }

    pub fn addrs(&self) -> &[IpAddr] {
        &self.0
    }

    fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => embedded_v4(&v6).map(IpAddr::V4).unwrap_or(ip),
            v4 => v4,
        };
        self.0.contains(&ip)
    }
}

#[cfg(unix)]
fn interface_addrs() -> Vec<IpAddr> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free below; we only read
    // sockaddr fields whose family says how large they are.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let addr = (*cur).ifa_addr;
            if !addr.is_null() {
                match (*addr).sa_family as i32 {
                    libc::AF_INET => {
                        let sin = &*(addr as *const libc::sockaddr_in);
                        out.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                            sin.sin_addr.s_addr,
                        ))));
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*(addr as *const libc::sockaddr_in6);
                        out.push(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
                    }
                    _ => {}
                }
            }
            cur = (*cur).ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(not(unix))]
fn interface_addrs() -> Vec<IpAddr> {
    Vec::new()
}

/// Split `host:port`, `[v6]:port` or a bare host (with `default_port`).
pub fn split_host_port(authority: &str, default_port: u16) -> (String, u16) {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some((h, tail)) = rest.split_once(']')
    {
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(default_port);
        return (h.to_string(), port);
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h.to_string(), p.parse().unwrap_or(default_port)),
        _ => (authority.to_string(), default_port),
    }
}

fn literal_listed(ip: IpAddr, allowed_hosts: &[String]) -> bool {
    allowed_hosts.iter().any(|entry| {
        let entry = entry.trim_start_matches('[').trim_end_matches(']');
        entry.parse::<IpAddr>().is_ok_and(|listed| listed == ip)
    })
}

/// Why the proxy refused to dial a destination.
#[derive(Debug)]
pub struct Refusal {
    pub reason: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

fn check(ip: IpAddr, allowed_hosts: &[String], host_addrs: &HostAddrs) -> Option<&'static str> {
    if literal_listed(ip, allowed_hosts) {
        return None;
    }
    denied_class(ip).or_else(|| host_addrs.contains(ip).then_some("host interface"))
}

/// Resolve `host` once and return an address the proxy may dial.
///
/// `allowed_hosts` are the proxy's allowed hosts; IP literals among them are
/// exempt from the denied set.
pub async fn resolve_checked(
    host: &str,
    port: u16,
    allowed_hosts: &[String],
) -> Result<SocketAddr, Refusal> {
    let host_addrs = HostAddrs::current();
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let refuse = |class: &str| Refusal {
        reason: format!("{target} resolves to a {class} address, which sandboxes may not reach"),
    };

    if let Ok(ip) = host.parse::<IpAddr>() {
        return match check(ip, allowed_hosts, &host_addrs) {
            None => Ok(SocketAddr::new(ip, port)),
            Some(class) => Err(refuse(class)),
        };
    }

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| Refusal {
            reason: format!("could not resolve {host}: {e}"),
        })?
        .collect();
    let mut first_denied = None;
    for addr in &resolved {
        match check(addr.ip(), allowed_hosts, &host_addrs) {
            None => return Ok(*addr),
            Some(class) => {
                first_denied.get_or_insert(class);
            }
        }
    }
    Err(match first_denied {
        Some(class) => refuse(class),
        None => Refusal {
            reason: format!("{host} has no addresses"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(s: &str) -> Option<&'static str> {
        denied_class(s.parse().unwrap())
    }

    #[test]
    fn denies_local_and_metadata_addresses() {
        assert_eq!(class("127.0.0.1"), Some("loopback"));
        assert_eq!(class("127.8.9.10"), Some("loopback"));
        assert_eq!(class("0.0.0.0"), Some("unspecified"));
        assert_eq!(class("169.254.169.254"), Some("cloud metadata"));
        assert_eq!(class("169.254.1.1"), Some("link-local"));
        assert_eq!(class("100.100.100.200"), Some("cloud metadata"));
        assert_eq!(class("168.63.129.16"), Some("cloud metadata"));
        assert_eq!(class("224.0.0.1"), Some("multicast"));
        assert_eq!(class("255.255.255.255"), Some("broadcast"));
        assert_eq!(class("::1"), Some("loopback"));
        assert_eq!(class("::"), Some("unspecified"));
        assert_eq!(class("fe80::1"), Some("link-local"));
        assert_eq!(class("ff02::1"), Some("multicast"));
        assert_eq!(class("fd00:ec2::254"), Some("cloud metadata"));
    }

    #[test]
    fn judges_ipv4_inside_ipv6() {
        assert_eq!(class("::ffff:127.0.0.1"), Some("loopback"));
        assert_eq!(class("::127.0.0.1"), Some("loopback"));
        assert_eq!(class("64:ff9b::a9fe:a9fe"), Some("cloud metadata"));
        assert_eq!(class("2002:7f00:1::"), Some("loopback"));
        assert_eq!(class("::ffff:8.8.8.8"), None);
    }

    #[test]
    fn allows_public_and_private_lan_addresses() {
        assert_eq!(class("8.8.8.8"), None);
        assert_eq!(class("10.0.0.5"), None);
        assert_eq!(class("192.168.1.20"), None);
        assert_eq!(class("2606:4700::1111"), None);
    }

    #[test]
    fn splits_authorities() {
        assert_eq!(split_host_port("a.com:8443", 443), ("a.com".into(), 8443));
        assert_eq!(split_host_port("a.com", 443), ("a.com".into(), 443));
        assert_eq!(split_host_port("[::1]:80", 443), ("::1".into(), 80));
        assert_eq!(split_host_port("[::1]", 443), ("::1".into(), 443));
        assert_eq!(split_host_port("::1", 443), ("::1".into(), 443));
    }

    #[tokio::test]
    async fn refuses_loopback_literal_and_name() {
        assert!(resolve_checked("127.0.0.1", 80, &[]).await.is_err());
        assert!(resolve_checked("localhost", 80, &[]).await.is_err());
        assert!(resolve_checked("::1", 80, &[]).await.is_err());
    }

    #[tokio::test]
    async fn listed_literal_is_exempt() {
        let allowed = vec!["127.0.0.1".to_string()];
        let addr = resolve_checked("127.0.0.1", 3000, &allowed).await.unwrap();
        assert_eq!(addr, "127.0.0.1:3000".parse().unwrap());
        // A name resolving to the listed literal grants nothing more.
        let addr = resolve_checked("localhost", 3000, &allowed).await;
        assert!(addr.is_ok_and(|a| a.ip().is_loopback()));
    }

    #[test]
    fn host_interface_addresses_are_found() {
        // Every host has at least a loopback interface.
        assert!(HostAddrs::current().0.iter().any(|ip| ip.is_loopback()));
    }
}
