//! A one-use hint, not a device list. Never persist or log network evidence.
use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::SystemTime;

const TTL: Duration = Duration::from_secs(180);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Network {
    local: Ipv4Addr,
    index: u32,
    gateway: Ipv4Addr,
    mac: [u8; 6],
    generation: u128,
}

impl Network {
    #[cfg(test)]
    pub(crate) fn simulated(generation: u128) -> Self {
        Self {
            local: Ipv4Addr::LOCALHOST,
            index: 1,
            gateway: Ipv4Addr::LOCALHOST,
            mac: [2; 6],
            generation,
        }
    }

    pub(crate) fn for_peer(peer: SocketAddr) -> Option<Self> {
        let IpAddr::V4(remote) = peer.ip() else {
            return None;
        };
        if !remote.is_private() {
            return None;
        }
        // UDP connect selects a route without sending a datagram.
        let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect(peer).ok()?;
        let IpAddr::V4(local) = socket.local_addr().ok()?.ip() else {
            return None;
        };
        let (interface, gateway) = crate::lyra::lan_gateway(local, remote)?;
        let index = interface.index?;
        let (mac, generation) = evidence(&interface, gateway)?;
        if mac == [0; 6] || mac[0] & 1 != 0 || generation == 0 {
            return None;
        }
        Some(Self {
            local,
            index,
            gateway,
            mac,
            generation,
        })
    }
}

#[cfg(windows)]
fn evidence(interface: &if_addrs::Interface, gateway: Ipv4Addr) -> Option<([u8; 6], u128)> {
    use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::*};
    let mut link = MIB_IF_ROW2 {
        InterfaceIndex: interface.index?,
        ..Default::default()
    };
    let mut entry = MIB_IPNET_ROW2 {
        InterfaceIndex: interface.index?,
        ..Default::default()
    };
    entry.Address = SOCKADDR_INET {
        Ipv4: SOCKADDR_IN {
            sin_family: AF_INET,
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(gateway.octets()),
                },
            },
            ..Default::default()
        },
    };
    // SAFETY: initialized, writable rows with a valid IPv4 discriminant. Read only
    // cached neighbour information; do not trigger resolution or a probe.
    if unsafe { GetIfEntry2(&mut link) != 0 || GetIpNetEntry2(&mut entry) != 0 }
        || link.OperStatus != 1
        || entry.State != NlnsReachable
        || entry.PhysicalAddressLength != 6
    {
        return None;
    }
    let g = link.NetworkGuid;
    let generation = (u128::from(g.data1) << 96)
        | (u128::from(g.data2) << 80)
        | (u128::from(g.data3) << 64)
        | u128::from(u64::from_be_bytes(g.data4));
    Some((entry.PhysicalAddress[..6].try_into().ok()?, generation))
}

#[cfg(target_os = "linux")]
fn evidence(interface: &if_addrs::Interface, gateway: Ipv4Addr) -> Option<([u8; 6], u128)> {
    let dir = Path::new("/sys/class/net").join(&interface.name);
    let read = |key: &str| {
        std::fs::read_to_string(dir.join(key))
            .ok()?
            .trim()
            .parse::<u128>()
            .ok()
    };
    if read("carrier")? != 1 {
        return None;
    }
    let generation = read("carrier_changes")?;
    let arp = std::fs::read_to_string("/proc/net/arp").ok()?;
    for row in arp.lines().skip(1) {
        let fields: Vec<_> = row.split_whitespace().collect();
        if fields.len() == 6
            && fields[0] == gateway.to_string()
            && fields[5] == interface.name
            && fields[1] == "0x1"
            && fields[2] == "0x2"
        {
            let bytes = fields[3]
                .split(':')
                .map(|b| u8::from_str_radix(b, 16))
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            return Some((bytes.try_into().ok()?, generation));
        }
    }
    None
}

#[cfg(not(any(windows, target_os = "linux")))]
fn evidence(_: &if_addrs::Interface, _: Ipv4Addr) -> Option<([u8; 6], u128)> {
    None
}

#[derive(Clone, Copy)]
pub(crate) struct Lease {
    network: Network,
    authenticated: Instant,
    wall: SystemTime,
    pub(crate) sharing: Option<[u8; 32]>,
}

impl Lease {
    pub(crate) fn new(network: Network, authenticated: Instant) -> Self {
        Self {
            network,
            authenticated,
            wall: SystemTime::now(),
            sharing: None,
        }
    }
    pub(super) fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.authenticated) < TTL
            && self.wall.elapsed().is_ok_and(|age| age < TTL)
    }
    pub(super) fn matches(&self, network: Option<Network>, now: Instant) -> bool {
        self.fresh(now) && network == Some(self.network)
    }
    pub(crate) fn valid(&self, network: Option<Network>, local: IpAddr) -> bool {
        self.fresh(Instant::now()) && local == self.network.local && network == Some(self.network)
    }
}
