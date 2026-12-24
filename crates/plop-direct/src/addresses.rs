//! Which addresses a connection uses: this computer's own, and those the other device names.

use std::net::{IpAddr, SocketAddr};

use crate::Error;

/// The addresses a connection can start from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Addresses {
    /// Those of the network adapters that lead somewhere.
    Adapters,
    These(Vec<IpAddr>),
}

/// Of each kind, IPv4 and IPv6.
const PER_ADAPTER: usize = 3;
const ALL: usize = 4;

impl Addresses {
    pub(crate) fn list(&self) -> Result<Vec<IpAddr>, Error> {
        match self {
            Self::These(addresses) => Ok(addresses.clone()),
            Self::Adapters => adapters(),
        }
    }
}

/// Only adapters with a gateway count. The switches of Hyper-V, WSL, Docker and virtual machines
/// have none, and no other device is reached through them.
#[cfg(windows)]
fn adapters() -> Result<Vec<IpAddr>, Error> {
    use ipconfig::{IfType, OperStatus};

    let adapters = ipconfig::get_adapters()
        .map_err(|e| Error::Setup(format!("the network adapters can't be listed: {e}")))?;
    let leading = adapters.iter().filter(|adapter| {
        adapter.oper_status() == OperStatus::IfOperStatusUp
            && adapter.if_type() != IfType::SoftwareLoopback
            && adapter.gateways().iter().any(|to| !to.is_unspecified())
    });
    Ok(choose(leading.map(|adapter| adapter.ip_addresses())))
}

/// Counts IPv4 and IPv6 apart: Windows lists every IPv6 address of an adapter first, and there can be
/// many.
fn choose<'a>(adapters: impl Iterator<Item = &'a [IpAddr]>) -> Vec<IpAddr> {
    let mut chosen = Vec::new();
    let mut all = [0; 2];
    for addresses in adapters {
        let mut own = [0; 2];
        for ip in addresses.iter().filter(|ip| reachable(**ip, false)) {
            let kind = usize::from(ip.is_ipv4());
            if own[kind] < PER_ADAPTER && all[kind] < ALL {
                own[kind] += 1;
                all[kind] += 1;
                chosen.push(*ip);
            }
        }
    }
    chosen
}

#[cfg(not(windows))]
fn adapters() -> Result<Vec<IpAddr>, Error> {
    let _ = (PER_ADAPTER, ALL);
    Err(Error::Setup(
        "listing network adapters is only done on Windows".into(),
    ))
}

/// Whether another device can have this address. Loopback only counts in tests.
pub(crate) fn reachable(ip: IpAddr, loopback: bool) -> bool {
    let link_local = match ip {
        IpAddr::V4(ip) => ip.is_link_local() || ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_unicast_link_local(),
    };
    !(ip.is_unspecified() || ip.is_multicast() || link_local || (ip.is_loopback() && !loopback))
}

/// A way to the other device, as it was sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub host: Host,
    pub port: u16,
    pub priority: u32,
    pub kind: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Host {
    Ip(IpAddr),
    /// Browsers hide their addresses behind such a name, which only their own network can find.
    Local(String),
}

impl Candidate {
    /// Reads one from its line, or nothing if it's of a kind that isn't used, such as TCP.
    pub fn read(line: &str, loopback: bool) -> Option<Self> {
        let line = line.strip_prefix("a=").unwrap_or(line);
        let mut words = line.strip_prefix("candidate:")?.split_ascii_whitespace();
        let (_foundation, component, transport) = (words.next()?, words.next()?, words.next()?);
        let priority = words.next()?.parse().ok()?;
        let (host, port) = (words.next()?, words.next()?.parse().ok()?);
        let kind = match (words.next()?, words.next()?) {
            ("typ", "host") => "host",
            ("typ", "srflx") => "srflx",
            _ => return None,
        };
        if component != "1" || !transport.eq_ignore_ascii_case("udp") || port == 0 {
            return None;
        }
        let host = match host.parse::<IpAddr>() {
            Ok(ip) => {
                let ip = ip.to_canonical();
                reachable(ip, loopback).then_some(Host::Ip(ip))?
            }
            Err(_) => Host::Local(local_name(host)?),
        };
        Some(Self {
            host,
            port,
            priority,
            kind,
        })
    }
}

/// Only names of the local network are looked up, so nobody can make this computer ask the
/// internet for a name of theirs.
fn local_name(host: &str) -> Option<String> {
    let name = host.strip_suffix(".local")?;
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
    (!name.is_empty() && name.len() <= 63 && name.chars().all(plain)).then(|| host.to_owned())
}

pub(crate) fn write_candidate(address: SocketAddr, priority: u32, kind: &str) -> String {
    let (ip, port) = (address.ip(), address.port());
    // The address behind a router's isn't told: nothing needs it.
    let related = match (kind, ip) {
        ("host", _) => "",
        (_, IpAddr::V4(_)) => " raddr 0.0.0.0 rport 0",
        (_, IpAddr::V6(_)) => " raddr :: rport 0",
    };
    format!("candidate:{priority} 1 udp {priority} {ip} {port} typ {kind}{related}")
}

/// The earlier an address is listed, the sooner it's tried. An address seen from outside comes
/// after every address of the computer itself.
pub(crate) fn priority(kind: &str, place: usize) -> u32 {
    let preference = if kind == "host" { 126 } else { 100 };
    let place = u32::try_from(place).unwrap_or(u32::MAX).min(65535);
    (preference << 24) | ((65535 - place) << 8) | 255
}

/// A session description without its candidates, and those lines.
pub(crate) fn split_description(sdp: &str) -> Result<(String, Vec<&str>), Error> {
    const LONGEST: usize = 16 << 10;
    if sdp.len() > LONGEST {
        return Err(Error::Violation("a session description that's too long"));
    }
    let is_way =
        |line: &&str| line.starts_with("a=candidate:") || line.starts_with("a=end-of-candidates");
    let (ways, rest): (Vec<&str>, Vec<&str>) = sdp.lines().partition(is_way);
    let mut media = rest.iter().filter(|line| line.starts_with("m="));
    let first = media
        .next()
        .is_some_and(|line| line.starts_with("m=application "));
    if !first || media.next().is_some() {
        return Err(Error::Violation(
            "a session description that isn't for one data channel",
        ));
    }
    // Others would let a certificate in that nobody checks this way.
    let proof = "a=fingerprint:sha-256 ";
    let is_proof = |line: &&str| {
        let start = line.get(..proof.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(proof))
    };
    if !rest.iter().any(is_proof) {
        return Err(Error::Violation(
            "a session description without a SHA-256 fingerprint",
        ));
    }
    let mut clean = rest.join("\r\n");
    clean.push_str("\r\n");
    Ok((clean, ways))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ways_that_can_work_are_read() {
        let read = |line: &str| Candidate::read(line, false);
        let host = read("candidate:1 1 udp 2130706431 192.168.1.7 5000 typ host").unwrap();
        assert_eq!(host.host, Host::Ip([192, 168, 1, 7].into()));
        assert_eq!((host.port, host.kind), (5000, "host"));
        let line = "a=candidate:842163049 1 UDP 1677729535 203.0.113.9 6000 typ srflx raddr 0.0.0.0 rport 0 generation 0";
        assert_eq!(read(line).unwrap().kind, "srflx");
        let name = "candidate:1 1 udp 1 5b9ba3ee-1c4d-4f0e-9f5b-0a1b2c3d4e5f.local 7 typ host";
        assert!(matches!(read(name).unwrap().host, Host::Local(_)));

        for useless in [
            "",
            "candidate:",
            "candidate:1 1 tcp 1 192.168.1.7 9 typ host tcptype active",
            "candidate:1 2 udp 1 192.168.1.7 9 typ host",
            "candidate:1 1 udp 1 192.168.1.7 0 typ host",
            "candidate:1 1 udp 1 192.168.1.7 99999 typ host",
            "candidate:1 1 udp 1 192.168.1.7 9 typ relay",
            "candidate:1 1 udp 1 127.0.0.1 9 typ host",
            "candidate:1 1 udp 1 ::ffff:127.0.0.1 9 typ host",
            "candidate:1 1 udp 1 0.0.0.0 9 typ host",
            "candidate:1 1 udp 1 224.0.0.251 5353 typ host",
            "candidate:1 1 udp 1 255.255.255.255 9 typ host",
            "candidate:1 1 udp 1 fe80::1 9 typ host",
            "candidate:1 1 udp 1 example.com 9 typ host",
            "candidate:1 1 udp 1 example.com.local 9 typ host",
            "candidate:1 1 udp 1 .local 9 typ host",
        ] {
            assert_eq!(read(useless), None, "{useless}");
        }
        assert!(Candidate::read("candidate:1 1 udp 1 127.0.0.1 9 typ host", true).is_some());
    }

    #[test]
    fn a_written_way_is_read_back() {
        for (address, kind) in [("192.168.1.7:9", "host"), ("[2001:db8::1]:9", "srflx")] {
            let address: SocketAddr = address.parse().unwrap();
            let line = write_candidate(address, priority(kind, 1), kind);
            let back = Candidate::read(&line, false).unwrap();
            assert_eq!(back.host, Host::Ip(address.ip()));
            assert_eq!((back.port, back.kind), (address.port(), kind));
        }
        assert!(priority("host", 0) > priority("host", 1));
        assert!(priority("host", 7) > priority("srflx", 0));
    }

    #[test]
    fn a_description_is_for_one_channel_and_loses_its_candidates() {
        let sdp = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 00\r\na=candidate:1 x\r\na=mid:0\r\na=end-of-candidates\r\n";
        let (clean, ways) = split_description(sdp).unwrap();
        assert_eq!(
            clean,
            "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 00\r\na=mid:0\r\n"
        );
        assert_eq!(ways, ["a=candidate:1 x", "a=end-of-candidates"]);
        let unproven = "m=application 9 x\r\na=fingerprint:sha-512 00\r\n";
        for bad in [
            "",
            "v=0\r\n",
            unproven,
            "m=audio 9 x\r\n",
            &format!("{sdp}{sdp}"),
        ] {
            assert!(split_description(bad).is_err());
        }
        assert!(split_description(&sdp.repeat(400)).is_err());
    }

    /// Lists only: nothing is bound to these addresses.
    #[cfg(windows)]
    #[test]
    fn the_adapters_can_be_listed() {
        let found = Addresses::Adapters.list().unwrap();
        assert!(found.len() <= 2 * ALL);
        assert!(found.iter().all(|ip| reachable(*ip, false)));
    }

    /// As Windows lists them: every IPv6 address of an adapter before its IPv4 ones.
    #[test]
    fn neither_kind_of_address_crowds_out_the_other() {
        let v6 = |last: u16| IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, last]);
        let v4 = |last: u8| IpAddr::from([192, 168, 1, last]);
        let link_local = "fe80::1".parse().unwrap();
        let main = [v6(1), v6(2), v6(3), link_local, v4(1)];
        assert_eq!(
            choose([&main[..]].into_iter()),
            [v6(1), v6(2), v6(3), v4(1)]
        );
        let long: Vec<IpAddr> = (1..=9).map(v6).chain((1..=9).map(v4)).collect();
        let more = [v6(10), v6(11), v4(10)];
        let chosen = choose([&long[..], &main[..], &more[..]].into_iter());
        let count = |is: fn(&IpAddr) -> bool| chosen.iter().filter(|ip| is(ip)).count();
        assert_eq!(count(IpAddr::is_ipv4), 4);
        assert_eq!(count(IpAddr::is_ipv6), 4);
        // The second adapter has a turn.
        assert!(chosen.contains(&v4(1)));
    }
}
