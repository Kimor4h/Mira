use super::usable;
use std::{
    collections::HashSet,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
};

/// Compare sets, not the OS enumeration order. Keep even down addresses in
/// the self filter, but never use a down interface to admit a BLE endpoint.
#[derive(Default, PartialEq, Eq)]
pub(super) struct Network {
    pub(super) local: HashSet<IpAddr>,
    pub(super) up: HashSet<(Option<u32>, String, IpAddr)>,
    pub(super) subnets: HashSet<(Ipv4Addr, Ipv4Addr)>,
}

impl Network {
    pub(super) fn current() -> io::Result<Self> {
        let mut network = Self::default();
        for interface in if_addrs::get_if_addrs()? {
            let ip = interface.ip().to_canonical();
            network.local.insert(ip);
            if interface.is_oper_up() && usable(ip) {
                network.up.insert((interface.index, interface.name, ip));
                if let if_addrs::IfAddr::V4(v4) = interface.addr {
                    network.subnets.insert((v4.ip, v4.netmask));
                }
            }
        }
        Ok(network)
    }

    pub(super) fn count(&self) -> usize {
        self.up
            .iter()
            .map(|(index, name, _)| (index, name))
            .collect::<HashSet<_>>()
            .len()
    }

    pub(super) fn allows(&self, addr: SocketAddrV4, route: Option<IpAddr>) -> bool {
        let ip = *addr.ip();
        if !ip.is_private() || addr.port() == 0 || self.local.contains(&IpAddr::V4(ip)) {
            return false;
        }
        let remote = u32::from(ip);
        let mut on_link = false;
        for &(local, mask) in &self.subnets {
            let mask = u32::from(mask);
            let host = !mask;
            if mask == 0
                || host & host.wrapping_add(1) != 0
                || u32::from(local) & mask != remote & mask
            {
                continue;
            }
            // Reject network and directed broadcast addresses, including on
            // overlapping subnets. Never synthesize a mask for missing data.
            if remote & host == 0 || remote & host == host {
                return false;
            }
            on_link |= route.is_none_or(|source| source == IpAddr::V4(local));
        }
        on_link
    }
}
