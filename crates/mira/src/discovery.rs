//! LAN discovery and service observation.
use crate::advertisement;
mod ble;
pub use ble::BleScanMode;
mod network;
mod schedule;
mod state;
use network::Network;
use schedule::Schedule;
use state::BrowseState;
#[cfg(test)]
mod tests;

use mdns_sd::{DaemonStatus, RecvTimeoutError, ServiceDaemon, ServiceEvent};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

const SERVICE: &str = "_lyra-mdns._udp.local.";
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
    pub mdns_error: bool,
    pub ble_available: bool,
    pub ble_extended: Option<bool>,
    pub ble_scan_mode: Option<BleScanMode>,
    pub ble_observed: usize,
    pub ble_endpoints: usize,
    pub unresolved: usize,
    pub local: usize,
    pub invalid: usize,
    pub missing_endpoint: usize,
    pub devices: Vec<Device>,
}

impl Report {
    pub fn hint(&self) -> &'static str {
        if !self.devices.is_empty() {
            if self.mdns_error {
                "已通过 BLE 发现设备，但 mDNS 发现服务异常，请检查网卡和 UDP 5353 绑定。"
            } else {
                "局域网发现正常。"
            }
        } else if self.interfaces == 0 {
            "没有可用的非回环地址，请检查以太网或 Wi-Fi。"
        } else if self.ble_observed > 0 {
            if self.mdns_error {
                "已收到 BLE 广播，尚未发现可用的同网端点；mDNS 发现服务异常，请检查网卡和 UDP 5353 绑定。"
            } else {
                "已收到 BLE 广播，尚未发现可用的同网端点。"
            }
        } else if self.invalid > 0 || self.missing_endpoint > 0 {
            "已收到小米服务信息，但广播格式不完整、不兼容或缺少可用私网地址。"
        } else if self.unresolved > 0 {
            "已看到服务名称，未取得完整记录。请尝试 --timeout 15。"
        } else if self.mdns_error {
            "mDNS 发现服务异常或状态查询失败，请检查网卡和 UDP 5353 绑定。"
        } else if self.mdns_ipv4 == 0 && self.mdns_ipv6 == 0 {
            "未能在任何接口加入 mDNS 组播，请检查网卡和 UDP 5353 绑定。"
        } else if self.ble_available && self.ble_extended == Some(false) {
            "请解锁设备，确认已开启设备互联且处于同一局域网；当前蓝牙不支持 BLE 5.0 扩展广播，可能无法收到手机的息屏扩展广播。"
        } else if self.ble_available && self.ble_scan_mode == Some(BleScanMode::Legacy) {
            "请解锁设备，确认已开启设备互联且处于同一局域网；当前 BLE 扩展扫描异常，已回退传统扫描，可能无法收到手机的息屏扩展广播。"
        } else {
            "请解锁设备，确认已开启设备互联且处于同一局域网，并检查 UDP 5353 组播是否受限。"
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerKind(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct DeviceId {
    pub device_type: u8,
    pub id: [u8; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub media: MediumSet,
    pub name: Option<String>,
    pub addr: SocketAddr,
    pub kind: PeerKind,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Medium {
    Ble = 0x02,
    Mdns = 0x04,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MediumSet(u8);
impl From<Medium> for MediumSet {
    fn from(medium: Medium) -> Self {
        Self(medium as u8)
    }
}
impl MediumSet {
    fn insert(&mut self, medium: Medium) {
        self.0 |= medium as u8;
    }
    pub(crate) fn contains(self, medium: Medium) -> bool {
        self.0 & medium as u8 != 0
    }
}

impl Endpoint {
    pub(crate) fn via_mdns(&self) -> bool {
        self.media.contains(Medium::Mdns)
    }
    pub(crate) fn validate_route(&self, source: IpAddr) -> io::Result<()> {
        if self.via_mdns() {
            return Ok(());
        }
        if let SocketAddr::V4(addr) = self.addr
            && Network::current()?.allows(addr, Some(source))
        {
            return Ok(());
        }
        Err(io::Error::other("蓝牙发现的地址已不在当前子网"))
    }
}

enum Observation {
    Pending,
    Local,
    Invalid,
    NoEndpoint {
        device: DeviceId,
        name_hidden: bool,
    },
    Remote {
        id: [u8; 4],
        device: Device,
        addr: SocketAddr,
        name_hidden: bool,
    },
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
    let device = DeviceId {
        device_type: ad.kind,
        id: ad.id,
    };
    let Some(port) = ad.port.filter(|_| remote) else {
        return Observation::NoEndpoint {
            device,
            name_hidden: ad.name_hidden,
        };
    };
    let Some(ip) = candidate else {
        return Observation::NoEndpoint {
            device,
            name_hidden: ad.name_hidden,
        };
    };
    Observation::Remote {
        id: ad.id,
        device: Device {
            name: ad.name,
            device_type: ad.kind,
        },
        addr: SocketAddr::new(ip, port.get()),
        name_hidden: ad.name_hidden,
    }
}

fn usable(ip: IpAddr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip, IpAddr::V4(v4) if v4.is_broadcast())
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
    All(&'a mut dyn FnMut(Candidates, Signals) -> io::Result<bool>),
}

#[derive(Default, Clone)]
pub(crate) struct Signals {
    pub network_changed: bool,
    pub ble_hint: bool,
    pub hidden_names: BTreeSet<DeviceId>,
}

pub(crate) fn monitor(
    timeout: Duration,
    stopped: &dyn Fn() -> bool,
    mut update: impl FnMut(Candidates, Signals) -> io::Result<bool>,
) -> io::Result<()> {
    run(timeout, None, Some(Target::All(&mut update)), stopped).map(|_| ())
}

const NETWORK_POLL: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(200);

struct Discovery {
    network: Network,
    network_epoch: u64,
    state: BrowseState,
    schedule: Schedule,
}

impl Discovery {
    fn new(network: Network, now: Instant) -> Self {
        Self {
            network,
            network_epoch: 0,
            state: BrowseState::default(),
            schedule: Schedule::new(now),
        }
    }
    fn refresh(&mut self, network: Network, now: Instant) -> bool {
        if self.network == network {
            return false;
        }
        self.network_epoch += 1;
        self.network = network;
        self.state = BrowseState::default();
        self.schedule = Schedule::new(now);
        true
    }
    fn observe_ble(
        &mut self,
        ad: advertisement::ble::Advertisement,
        seen: Instant,
        now: Instant,
    ) -> bool {
        if now.saturating_duration_since(seen) >= state::BLE_TTL {
            return false;
        }
        let key = DeviceId {
            device_type: ad.kind,
            id: ad.id,
        };
        if !self.state.observe_ble(ad, seen, &self.network) {
            return false;
        }
        if self.schedule.hint(now) {
            true
        } else {
            self.state.defer_ble_probe(key);
            false
        }
    }
}

trait MdnsSource {
    fn recv_timeout(&mut self, timeout: Duration) -> Result<ServiceEvent, RecvTimeoutError>;
    fn rebrowse(&mut self, state: &mut BrowseState, local: &HashSet<IpAddr>) -> io::Result<()>;
    fn multicast_counts(&self) -> io::Result<(usize, usize)>;
}

trait BleSource {
    fn state(&self) -> ble::ScannerState;
    fn extended(&self) -> Option<bool>;
    fn scan_mode(&self) -> Option<BleScanMode>;
    fn pending(&self) -> Vec<(Instant, advertisement::ble::Fragments)>;
}

struct Mdns {
    daemon: ServiceDaemon,
    events: mdns_sd::Receiver<ServiceEvent>,
}
impl Mdns {
    fn start(daemon: ServiceDaemon) -> io::Result<Self> {
        let events = daemon.browse(SERVICE).map_err(io::Error::other)?;
        Ok(Self { daemon, events })
    }
}
impl Drop for Mdns {
    fn drop(&mut self) {
        let _ = self.daemon.stop_browse(SERVICE);
        let _ = self.daemon.shutdown();
    }
}

impl MdnsSource for Mdns {
    fn recv_timeout(&mut self, timeout: Duration) -> Result<ServiceEvent, RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }

    fn rebrowse(&mut self, state: &mut BrowseState, local: &HashSet<IpAddr>) -> io::Result<()> {
        let next = self.daemon.browse(SERVICE).map_err(io::Error::other)?;
        for event in self.events.try_iter() {
            state.observe(event, local);
        }
        self.events = next;
        Ok(())
    }

    fn multicast_counts(&self) -> io::Result<(usize, usize)> {
        let status = self
            .daemon
            .status()
            .map_err(io::Error::other)?
            .recv_timeout(Duration::from_secs(1))
            .map_err(io::Error::other)?;
        let DaemonStatus::Running(running) = status else {
            return Err(io::Error::other("无法读取 mDNS 组播状态"));
        };
        let joined =
            |m: &mdns_sd::Membership| m.is_joined() && m.addrs().iter().copied().any(usable);
        let (mut ipv4, mut ipv6) = (0usize, 0usize);
        for interface in running.enabled_intfs() {
            ipv4 += usize::from(interface.ipv4().is_some_and(joined));
            ipv6 += usize::from(interface.ipv6().is_some_and(joined));
        }
        Ok((ipv4, ipv6))
    }
}

impl BleSource for ble::BleScanner {
    fn state(&self) -> ble::ScannerState {
        ble::BleScanner::state(self)
    }

    fn extended(&self) -> Option<bool> {
        ble::BleScanner::extended(self)
    }

    fn scan_mode(&self) -> Option<BleScanMode> {
        ble::BleScanner::scan_mode(self)
    }

    fn pending(&self) -> Vec<(Instant, advertisement::ble::Fragments)> {
        ble::BleScanner::pending(self).collect()
    }
}

struct Driver<M, B> {
    now: Box<dyn FnMut() -> Instant>,
    network: Box<dyn FnMut() -> io::Result<Network>>,
    start_mdns: Box<dyn FnMut() -> io::Result<M>>,
    start_ble: Box<dyn FnMut() -> Option<B>>,
    sleep: Box<dyn FnMut(Duration)>,
}

fn run(
    timeout: Duration,
    callback: Option<&mut OnChange<'_>>,
    target: Option<Target<'_>>,
    stopped: &dyn Fn() -> bool,
) -> io::Result<(Report, Option<Endpoint>)> {
    let mut driver = Driver {
        now: Box::new(Instant::now),
        network: Box::new(Network::current),
        start_mdns: Box::new(|| Mdns::start(ServiceDaemon::new().map_err(io::Error::other)?)),
        start_ble: Box::new(|| Some(ble::BleScanner::start())),
        sleep: Box::new(std::thread::sleep),
    };
    run_with(&mut driver, timeout, callback, target, stopped)
}

fn run_with<M: MdnsSource, B: BleSource>(
    driver: &mut Driver<M, B>,
    timeout: Duration,
    callback: Option<&mut OnChange<'_>>,
    mut target: Option<Target<'_>>,
    stopped: &dyn Fn() -> bool,
) -> io::Result<(Report, Option<Endpoint>)> {
    let network = (driver.network)()?;
    if network.up.is_empty() {
        return Ok((Report::default(), None));
    }
    let scanner = (driver.start_ble)();
    let (mut mdns, mut mdns_err) = match (driver.start_mdns)() {
        Ok(mdns) => (Some(mdns), None),
        Err(err) => (None, Some(err)),
    };
    let mut discovery = Discovery::new(network, (driver.now)());
    discovery.state.mdns_error = mdns_err.is_some();
    let ble_ever_available = browse_with(
        driver,
        &mut mdns,
        &mut mdns_err,
        &mut discovery,
        scanner,
        timeout,
        callback,
        target.as_mut(),
        stopped,
    )?;
    if stopped() {
        return Ok((Report::default(), None));
    }
    let mut report = discovery.state.snapshot(discovery.network.count());
    if let Some(active_mdns) = mdns.as_ref() {
        match active_mdns.multicast_counts() {
            Ok((ipv4, ipv6)) => {
                report.mdns_ipv4 = ipv4;
                report.mdns_ipv6 = ipv6;
            }
            Err(_) => {
                report.mdns_error = true;
            }
        }
    } else {
        report.mdns_error = true;
        if !ble_ever_available
            && report.ble_observed == 0
            && discovery.state.candidates().is_empty()
        {
            let detail = mdns_err
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| "mDNS 服务不可用".into());
            return Err(io::Error::other(format!(
                "mDNS 和 BLE 发现均不可用：{detail}"
            )));
        }
    }
    let endpoint = match target {
        Some(Target::Named(name)) => discovery.state.named_peer(name)?,
        _ => None,
    };
    Ok((report, endpoint))
}

#[allow(clippy::too_many_arguments)]
fn browse_with<M: MdnsSource, B: BleSource>(
    driver: &mut Driver<M, B>,
    mdns: &mut Option<M>,
    mdns_err: &mut Option<io::Error>,
    discovery: &mut Discovery,
    mut scanner: Option<B>,
    timeout: Duration,
    mut callback: Option<&mut OnChange<'_>>,
    mut target: Option<&mut Target<'_>>,
    stopped: &dyn Fn() -> bool,
) -> io::Result<bool> {
    let mut previous = Vec::new();
    let start = (driver.now)();
    let mut last_check = start;
    let mut reported_epoch = discovery.network_epoch;
    let mut ble_ever_available = false;
    while !stopped() {
        let now = (driver.now)();
        if now.saturating_duration_since(last_check) >= NETWORK_POLL {
            last_check = now;
            if discovery.refresh((driver.network)()?, now) {
                // Replacing both receivers fences late callbacks from the old network.
                scanner = scanner.and_then(|_| (driver.start_ble)());
                match (driver.start_mdns)() {
                    Ok(next_mdns) => {
                        *mdns = Some(next_mdns);
                        *mdns_err = None;
                        discovery.state.mdns_error = false;
                    }
                    Err(err) => {
                        *mdns = None;
                        *mdns_err = Some(err);
                        discovery.state.mdns_error = true;
                    }
                }
            }
        }
        let state = &mut discovery.state;
        state.expire(now);
        let ble_state = scanner.as_ref().map(BleSource::state);
        state.ble_available = ble_state == Some(ble::ScannerState::Running);
        state.ble_extended = scanner.as_ref().and_then(BleSource::extended);
        state.ble_scan_mode = scanner.as_ref().and_then(BleSource::scan_mode);
        if state.ble_available {
            ble_ever_available = true;
        }
        let mut ble_hint = false;
        if let Some(active_scanner) = scanner.as_ref() {
            for (seen, fragments) in active_scanner.pending() {
                if let Some(ad) = fragments.decode() {
                    ble_hint |= discovery.observe_ble(ad, seen, now);
                }
            }
        }
        if discovery.state.ble_observed() > 0 {
            ble_ever_available = true;
        }
        if let Some(emit) = callback.as_deref_mut() {
            discovery.state.notify_if_changed(&mut previous, emit)?;
        }
        let ble_failed = match ble_state {
            None => true,
            Some(ble::ScannerState::Exited) => !ble_ever_available,
            Some(ble::ScannerState::Starting | ble::ScannerState::Running) => false,
        };
        if mdns.is_none()
            && ble_failed
            && discovery.state.candidates().is_empty()
            && discovery.state.ble_observed() == 0
        {
            let detail = mdns_err
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| "mDNS 服务不可用".into());
            return Err(io::Error::other(format!(
                "mDNS 和 BLE 发现均不可用：{detail}"
            )));
        }
        if now.saturating_duration_since(start) >= timeout {
            break;
        }
        if let Some(Target::All(update)) = target.as_deref_mut()
            && update(
                discovery.state.candidates(),
                Signals {
                    network_changed: discovery.network_epoch != reported_epoch,
                    ble_hint,
                    hidden_names: discovery.state.hidden_names(),
                },
            )?
        {
            break;
        }
        reported_epoch = discovery.network_epoch;
        let now = (driver.now)();
        let remaining = timeout.saturating_sub(now.saturating_duration_since(start));
        if let Some(active_mdns) = mdns.as_mut() {
            let wait = discovery.schedule.wait(now);
            if wait.is_zero() {
                match active_mdns.rebrowse(&mut discovery.state, &discovery.network.local) {
                    Ok(()) => {
                        discovery.schedule.queried(now);
                        continue;
                    }
                    Err(err) => {
                        *mdns = None;
                        *mdns_err = Some(err);
                        discovery.state.mdns_error = true;
                        continue;
                    }
                }
            }
            match active_mdns.recv_timeout(remaining.min(wait).min(TICK)) {
                Ok(ServiceEvent::SearchStopped(_)) | Err(RecvTimeoutError::Disconnected) => {
                    *mdns = None;
                    *mdns_err = Some(io::Error::other("mDNS 发现服务提前停止"));
                    discovery.state.mdns_error = true;
                }
                Ok(event) => discovery.state.observe(event, &discovery.network.local),
                Err(RecvTimeoutError::Timeout) => (),
            }
        } else {
            (driver.sleep)(remaining.min(TICK));
        }
    }
    Ok(ble_ever_available)
}

#[cfg(test)]
fn browse(
    mdns: Mdns,
    discovery: &mut Discovery,
    scanner: Option<ble::BleScanner>,
    timeout: Duration,
    callback: Option<&mut OnChange<'_>>,
    target: Option<&mut Target<'_>>,
    stopped: &dyn Fn() -> bool,
) -> io::Result<()> {
    let mut driver = Driver {
        now: Box::new(Instant::now),
        network: Box::new(Network::current),
        start_mdns: Box::new(|| Mdns::start(ServiceDaemon::new().map_err(io::Error::other)?)),
        start_ble: Box::new(|| Some(ble::BleScanner::start())),
        sleep: Box::new(std::thread::sleep),
    };
    let mut slot = Some(mdns);
    let mut err = None;
    browse_with(
        &mut driver,
        &mut slot,
        &mut err,
        discovery,
        scanner,
        timeout,
        callback,
        target,
        stopped,
    )
    .map(|_| ())
}
