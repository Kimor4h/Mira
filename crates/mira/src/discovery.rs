//! LAN discovery and service observation.
use crate::advertisement;
#[cfg(test)]
mod tests;

use mdns_sd::{DaemonStatus, RecvTimeoutError, ServiceDaemon, ServiceEvent};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    io,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

const SERVICE: &str = "_lyra-mdns._udp.local.";
// Query again after six seconds instead of letting retries back off for minutes.
const REFRESH: Duration = Duration::from_secs(6);
const MAX_SERVICES: usize = 64;

/// A device seen on the LAN. An advertisement never implies a trusted session.
#[derive(Clone, Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Device {
    pub name: Option<String>,
    pub device_type: u8,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub interfaces: usize,
    pub mdns_ipv4: usize,
    pub mdns_ipv6: usize,
    pub unresolved: usize,
    pub local: usize,
    pub invalid: usize,
    pub missing_endpoint: usize,
    pub devices: Vec<Device>,
}

impl Report {
    pub fn hint(&self) -> &'static str {
        if !self.devices.is_empty() {
            "局域网发现正常。"
        } else if self.interfaces == 0 {
            "没有可用的非回环地址，请检查以太网或 Wi-Fi。"
        } else if self.invalid > 0 || self.missing_endpoint > 0 {
            "已收到小米服务信息，但广播格式不完整、不兼容或缺少可用私网地址。"
        } else if self.unresolved > 0 {
            "已看到服务名称，未取得完整记录。请尝试 --timeout 15。"
        } else if self.mdns_ipv4 == 0 && self.mdns_ipv6 == 0 {
            "未能在任何接口加入 mDNS 组播，请检查网卡和 UDP 5353 绑定。"
        } else {
            "请解锁设备，确认已开启设备互联且处于同一局域网，并检查 UDP 5353 组播是否受限。"
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerKind(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DeviceId {
    pub device_type: u8,
    pub id: [u8; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub name: Option<String>,
    pub addr: SocketAddr,
    pub kind: PeerKind,
}

enum Observation {
    Pending,
    Local,
    Invalid,
    NoEndpoint,
    Remote([u8; 4], Device, SocketAddr),
}

fn classify(
    addresses: impl Iterator<Item = IpAddr>,
    local: &HashSet<IpAddr>,
    txt: Option<&[u8]>,
) -> Observation {
    let mut remote = false;
    let mut candidate = None;
    for addr in addresses.map(|ip| ip.to_canonical()) {
        if local.contains(&addr) || addr.is_loopback() {
            return Observation::Local;
        }
        remote |= usable(addr);
        // Public or unscoped link-local IPv6 addresses are not connection targets.
        match addr {
            IpAddr::V4(v4) if v4.is_private() || v4.is_link_local() => candidate = Some(addr),
            IpAddr::V6(v6) if v6.is_unique_local() && candidate.is_none() => candidate = Some(addr),
            _ => {}
        }
    }
    let Some(ad) = txt.and_then(advertisement::decode) else {
        return Observation::Invalid;
    };
    let Some(port) = ad.port.filter(|_| remote) else {
        return Observation::NoEndpoint;
    };
    let Some(ip) = candidate else {
        return Observation::NoEndpoint;
    };
    Observation::Remote(
        ad.id,
        Device {
            name: ad.name,
            device_type: ad.kind,
        },
        SocketAddr::new(ip, port.get()),
    )
}

fn usable(ip: IpAddr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip, IpAddr::V4(v4) if v4.is_broadcast())
}

#[derive(Default)]
struct BrowseState(BTreeMap<String, Observation>);

impl BrowseState {
    fn observe(&mut self, event: ServiceEvent, local: &HashSet<IpAddr>) {
        match event {
            ServiceEvent::ServiceFound(_, key) => {
                if self.0.len() < MAX_SERVICES {
                    self.0
                        .entry(key.to_ascii_lowercase())
                        .or_insert(Observation::Pending);
                }
            }
            ServiceEvent::ServiceResolved(service) => {
                let status = classify(
                    service.get_addresses().iter().map(|ip| ip.to_ip_addr()),
                    local,
                    service.get_property_val("AppData").flatten(),
                );
                let key = service.get_fullname().to_ascii_lowercase();
                if self.0.len() < MAX_SERVICES || self.0.contains_key(&key) {
                    self.0.insert(key, status);
                }
            }
            ServiceEvent::ServiceRemoved(_, key) => {
                self.0.remove(&key.to_ascii_lowercase());
            }
            _ => {}
        }
    }

    fn notify_if_changed(
        &self,
        previous: &mut Vec<Device>,
        emit: &mut OnChange<'_>,
    ) -> io::Result<()> {
        let current = self.snapshot(0).devices;
        if current != *previous {
            emit(&current)?;
            *previous = current;
        }
        Ok(())
    }

    fn candidates(&self) -> Candidates {
        let mut candidates = Candidates::new();
        for observation in self.0.values() {
            if let Observation::Remote(id, device, addr) = observation {
                let key = DeviceId {
                    device_type: device.device_type,
                    id: *id,
                };
                let peer = candidates.entry(key).or_insert_with(|| Endpoint {
                    addr: *addr,
                    kind: PeerKind(device.device_type),
                    name: device.name.clone(),
                });
                if addr.is_ipv4() {
                    peer.addr = *addr;
                }
                if peer.name.is_none() {
                    peer.name.clone_from(&device.name);
                }
            }
        }
        candidates
    }

    fn named_peer(&self, name: &str) -> io::Result<Option<Endpoint>> {
        let mut matches = self
            .candidates()
            .into_values()
            .filter(|peer| peer.name.as_deref() == Some(name));
        let found = matches.next();
        if matches.next().is_some() {
            return Err(io::Error::other("发现同名设备，请先修改设备名称"));
        }
        Ok(found)
    }

    fn snapshot(&self, interfaces: usize) -> Report {
        let mut result = Report {
            interfaces,
            ..Report::default()
        };
        let mut unique = BTreeMap::new();
        for observation in self.0.values() {
            match observation {
                Observation::Pending => result.unresolved += 1,
                Observation::Local => result.local += 1,
                Observation::Invalid => result.invalid += 1,
                Observation::NoEndpoint => result.missing_endpoint += 1,
                Observation::Remote(id, device, _) => {
                    unique
                        .entry(DeviceId {
                            device_type: device.device_type,
                            id: *id,
                        })
                        .and_modify(|previous: &mut Device| {
                            if previous.name.is_none() {
                                previous.name.clone_from(&device.name);
                            }
                        })
                        .or_insert_with(|| device.clone());
                }
            }
        }
        result.devices = unique.into_values().collect();
        result
    }
}

/// Browse for the full interval so a fast reply doesn't hide other devices.
pub fn discover(timeout: Duration) -> io::Result<Report> {
    run(timeout, None, None, &|| false).map(|(report, _)| report)
}

type OnChange<'a> = dyn FnMut(&[Device]) -> io::Result<()> + 'a;

/// Emit full snapshots when the visible device list changes, starting from empty.
pub fn watch(
    timeout: Duration,
    mut callback: impl FnMut(&[Device]) -> io::Result<()>,
) -> io::Result<Report> {
    run(timeout, Some(&mut callback), None, &|| false).map(|(report, _)| report)
}

/// Resolve one uniquely named device that advertised a usable local address.
pub(crate) fn find_peer(name: &str, timeout: Duration) -> io::Result<Option<Endpoint>> {
    find_until(name, timeout, &|| false)
}

pub(crate) fn find_until(
    name: &str,

    timeout: Duration,
    stopped: &dyn Fn() -> bool,
) -> io::Result<Option<Endpoint>> {
    run(timeout, None, Some(Target::Named(name)), stopped).map(|(_, endpoint)| endpoint)
}

pub(crate) type Candidates = BTreeMap<DeviceId, Endpoint>;

enum Target<'a> {
    Named(&'a str),
    All(&'a mut dyn FnMut(Candidates) -> io::Result<bool>),
}

pub(crate) fn monitor(
    timeout: Duration,
    stopped: &dyn Fn() -> bool,
    mut update: impl FnMut(Candidates) -> io::Result<bool>,
) -> io::Result<()> {
    run(timeout, None, Some(Target::All(&mut update)), stopped).map(|_| ())
}

fn run(
    timeout: Duration,
    callback: Option<&mut OnChange<'_>>,
    mut target: Option<Target<'_>>,
    stopped: &dyn Fn() -> bool,
) -> io::Result<(Report, Option<Endpoint>)> {
    let mut local = HashSet::new();
    let mut interfaces = HashSet::new();
    for interface in if_addrs::get_if_addrs()? {
        let ip = interface.ip().to_canonical();
        local.insert(ip);
        if usable(ip) && interface.is_oper_up() {
            interfaces.insert((interface.index, interface.name));
        }
    }
    if interfaces.is_empty() {
        return Ok((Report::default(), None));
    }
    let daemon = ServiceDaemon::new().map_err(io::Error::other)?;
    let result =
        browse(&daemon, &local, timeout, callback, target.as_mut(), stopped).and_then(|state| {
            if stopped() {
                return Ok((Report::default(), None));
            }
            let mut report = state.snapshot(interfaces.len());
            let status = daemon
                .status()
                .map_err(io::Error::other)?
                .recv_timeout(Duration::from_secs(1))
                .map_err(io::Error::other)?;
            let DaemonStatus::Running(running) = status else {
                return Err(io::Error::other("无法读取 mDNS 组播状态"));
            };
            let joined =
                |m: &mdns_sd::Membership| m.is_joined() && m.addrs().iter().copied().any(usable);
            for interface in running.enabled_intfs() {
                report.mdns_ipv4 += usize::from(interface.ipv4().is_some_and(joined));
                report.mdns_ipv6 += usize::from(interface.ipv6().is_some_and(joined));
            }
            let endpoint = match target {
                Some(Target::Named(name)) => state.named_peer(name)?,
                _ => None,
            };
            Ok((report, endpoint))
        });
    let _ = daemon.stop_browse(SERVICE);
    if let Ok(stopped) = daemon.shutdown() {
        let _ = stopped.recv_timeout(Duration::from_millis(500));
    }
    result
}

fn browse(
    daemon: &ServiceDaemon,
    local: &HashSet<IpAddr>,
    timeout: Duration,
    mut callback: Option<&mut OnChange<'_>>,
    mut target: Option<&mut Target<'_>>,
    stopped: &dyn Fn() -> bool,
) -> io::Result<BrowseState> {
    let mut events = daemon.browse(SERVICE).map_err(io::Error::other)?;
    let mut state = BrowseState::default();
    let mut previous = Vec::new();
    let start = Instant::now();
    let mut last_query = start;
    while let Some(mut remaining) = timeout.checked_sub(start.elapsed()) {
        if stopped() {
            break;
        }
        if let Some(Target::All(update)) = target.as_deref_mut() {
            remaining = remaining.min(Duration::from_millis(200));
            if update(state.candidates())? {
                break;
            }
        }
        if let Some(Target::Named(name)) = target.as_deref() {
            // A late advertisement can reveal a second match. Observe the entire
            // bounded search window, but fail as soon as ambiguity is known.
            remaining = remaining.min(Duration::from_millis(250));
            state.named_peer(name)?;
        }
        let wait = REFRESH.saturating_sub(last_query.elapsed());
        if wait.is_zero() {
            // Re-browse replaces the listener. Keep the daemon's DNS cache and TTL tracking.
            let next = daemon.browse(SERVICE).map_err(io::Error::other)?;
            for event in events.try_iter() {
                state.observe(event, local);
            }
            events = next;
            last_query = Instant::now();
            if let Some(emit) = callback.as_deref_mut() {
                state.notify_if_changed(&mut previous, emit)?;
            }
            continue;
        }
        match events.recv_timeout(remaining.min(wait)) {
            Ok(ServiceEvent::SearchStopped(_)) | Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("mDNS 发现服务提前停止"));
            }
            Ok(event) => {
                state.observe(event, local);
                if let Some(emit) = callback.as_deref_mut() {
                    state.notify_if_changed(&mut previous, emit)?;
                }
            }
            Err(RecvTimeoutError::Timeout) => continue,
        }
    }
    Ok(state)
}
