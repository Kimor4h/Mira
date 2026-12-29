//! Some LANs source-NAT a phone-initiated UDP flow at the router. Only the
//! system gateway on the phone's own LAN can be an alternate source. This is
//! a routing decision, not authentication: application records still need the
//! per-transfer key and a matching request before we read clipboard data.
use std::net::{IpAddr, Ipv4Addr};

pub(super) fn for_peer(local: IpAddr, peer: IpAddr) -> Option<IpAddr> {
    let (IpAddr::V4(local), IpAddr::V4(peer)) = (local, peer) else {
        return None;
    };
    lan_gateway(local, peer).map(|(_, gateway)| IpAddr::V4(gateway))
}

pub(crate) fn lan_gateway(
    local: Ipv4Addr,
    peer: Ipv4Addr,
) -> Option<(if_addrs::Interface, Ipv4Addr)> {
    if !local.is_private() || !peer.is_private() || local == peer {
        return None;
    }
    let interface = if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find(|i| i.ip() == IpAddr::V4(local))?;
    let if_addrs::IfAddr::V4(ref addr) = interface.addr else {
        return None;
    };
    let gateway = lookup(&interface, local)?;
    same_lan(local, peer, gateway, addr.prefixlen).then_some((interface, gateway))
}

fn same_lan(local: Ipv4Addr, peer: Ipv4Addr, gateway: Ipv4Addr, prefix: u8) -> bool {
    if !(1..=30).contains(&prefix) || !gateway.is_private() || gateway == local || gateway == peer {
        return false;
    }
    let mask = u32::MAX << (32 - prefix);
    let network = local.to_bits() & mask;
    peer.to_bits() & mask == network
        && gateway.to_bits() & mask == network
        && gateway.to_bits() != network
        && gateway.to_bits() != network | !mask
}

#[cfg(windows)]
fn lookup(interface: &if_addrs::Interface, local: Ipv4Addr) -> Option<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};
    let mut row = MIB_IPFORWARDROW::default();
    // SAFETY: the row is writable for the call; addresses are in network byte order.
    let status = unsafe { GetBestRoute(0, u32::from_ne_bytes(local.octets()), &mut row) };
    (status == 0 && row.dwForwardMask == 0 && row.dwForwardIfIndex == interface.index?)
        .then(|| Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes()))
}

#[cfg(target_os = "linux")]
fn lookup(interface: &if_addrs::Interface, _: Ipv4Addr) -> Option<Ipv4Addr> {
    let routes = std::fs::read_to_string("/proc/net/route").ok()?;
    routes
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            if fields.next()? != interface.name || fields.next()? != "00000000" {
                return None;
            }
            let gateway = u32::from_str_radix(fields.next()?, 16).ok()?;
            let flags = u32::from_str_radix(fields.next()?, 16).ok()?;
            let metric = fields.nth(2)?.parse::<u32>().ok()?;
            (flags & 3 == 3 && fields.next()? == "00000000").then_some((metric, gateway))
        })
        .min()
        .map(|(_, addr)| Ipv4Addr::from(addr.to_ne_bytes()))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn lookup(_: &if_addrs::Interface, _: Ipv4Addr) -> Option<Ipv4Addr> {
    None
}

#[test]
fn only_a_distinct_gateway_on_the_phone_lan_is_eligible() {
    let ip = |n| Ipv4Addr::new(192, 168, 5, n);
    assert!(same_lan(ip(2), ip(3), ip(1), 24));
    for invalid in [ip(0), ip(2), ip(3), ip(255), Ipv4Addr::new(192, 168, 6, 1)] {
        assert!(!same_lan(ip(2), ip(3), invalid, 24));
    }
    assert!(!same_lan(ip(2), ip(130), ip(1), 25));
    assert!(!same_lan(ip(2), ip(3), ip(1), 0));
}
