//! The only way to a socket address: loopback and private LAN, nothing else (docs/CONTRACT.md).
use crate::NetError;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_local(IpAddr::V4(v4)),
            // ::1, unique local fc00::/7, link local fe80::/10
            None => v6.is_loopback() || v6.segments()[0] & 0xfe00 == 0xfc00 || v6.segments()[0] & 0xffc0 == 0xfe80,
        },
    }
}

/// Parses `ip[:port]` or `localhost[:port]`. Host names are not looked up: a name could point anywhere.
pub fn local_address(s: &str) -> Result<SocketAddr, NetError> {
    let refuse = || NetError::Refused(s.to_string());
    let addr = if let Ok(a) = s.parse::<SocketAddr>() {
        a
    } else if let Ok(ip) = s.parse::<IpAddr>() {
        SocketAddr::new(ip, 25565)
    } else {
        let (host, port) = match s.split_once(':') { Some((h, p)) => (h, p.parse().map_err(|_| refuse())?), None => (s, 25565) };
        if !host.eq_ignore_ascii_case("localhost") { return Err(refuse()); }
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    };
    if is_local(addr.ip()) { Ok(addr) } else { Err(refuse()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_and_private_lan() {
        for ok in ["127.0.0.1", "127.5.5.5:1", "localhost", "LocalHost:25566", "10.0.0.2", "172.16.0.1:25565", "172.31.255.255", "192.168.1.20:25565", "169.254.1.1", "[::1]:25565", "::1", "fd00::1", "[fe80::1]:2", "::ffff:192.168.0.1"] {
            assert!(local_address(ok).is_ok(), "{ok}");
        }
        for no in ["8.8.8.8", "1.1.1.1:25565", "172.32.0.1", "172.15.0.1", "192.169.0.1", "100.64.0.1", "0.0.0.0", "255.255.255.255", "224.0.0.1", "2001:db8::1", "[2606:4700::1111]:25565", "::ffff:8.8.8.8", "::", "example.com", "play.example.org:25565", "localhost.example.com", "127.1", "127.0.0.1.nip.io", "", "localhost:x"] {
            assert!(matches!(local_address(no), Err(NetError::Refused(_))), "{no}");
            let cfg = crate::Config { address: no.to_string(), ..Default::default() };
            assert!(matches!(crate::connect(cfg), Err(NetError::Refused(_))), "{no}");
            assert!(matches!(crate::status(no), Err(NetError::Refused(_))), "{no}");
        }
    }
}
