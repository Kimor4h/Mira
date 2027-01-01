//! Foreground connection supervisor. Never persists LAN addresses or message contents.
use crate::account::cert::Credentials;
use crate::clipboard::ClipboardSync;
use crate::diagnostics::Fault;
use crate::discovery::Endpoint;
pub use crate::lyra::ClipboardIssue;
use crate::lyra::{ConnectionReport, Lifetime, SessionEvent, exchange};
use serde::Serialize;
use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// Inclusive idle timeout bounds in seconds, shared by CLI and configuration.
pub const IDLE_SECONDS: std::ops::RangeInclusive<u64> = 10..=600;

mod automatic;
pub(crate) mod recovery;
use recovery::{Lease, Network};
pub(crate) mod standby;
use standby::{Kind, Recorder, Trace};
mod credentials;
pub(crate) use automatic::probe;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConnectionTarget<'a> {
    Auto,
    Named(&'a str),
}

impl<'a> From<Option<&'a str>> for ConnectionTarget<'a> {
    fn from(value: Option<&'a str>) -> Self {
        value.map_or(Self::Auto, Self::Named)
    }
}

// Compatibility with callers using the original string-based API.
impl<'a> From<&'a str> for ConnectionTarget<'a> {
    fn from(value: &'a str) -> Self {
        Self::Named(value)
    }
}

impl<'a> From<&'a String> for ConnectionTarget<'a> {
    fn from(value: &'a String) -> Self {
        value.as_str().into()
    }
}

const SEARCH: Duration = Duration::from_secs(30);
const STABLE: Duration = Duration::from_secs(30);
const MAX_DELAY: u64 = 30;

fn lock(dir: &Path) -> io::Result<File> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    let file = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join("daemon.lock"))?;
    file.try_lock().map_err(|err| match err {
        TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::AlreadyExists,
            "已有 Mira 常驻连接，请先按 Ctrl+C 停止它",
        ),
        TryLockError::Error(err) => err,
    })?;
    Ok(file)
}

/// Hold the guard while running the daemon or modifying its local identity.
pub fn guard() -> io::Result<File> {
    let home = std::env::home_dir().ok_or_else(|| io::Error::other("找不到用户主目录"))?;
    lock(&home.join(".mira"))
}

/// Exclusive ownership of daemon.lock for a transaction that also updates sharing.
#[must_use = "keep the guard alive for the entire transaction"]
pub struct ServiceGuard(#[allow(dead_code, reason = "the file owns the OS lock until drop")] File);

pub fn acquire_guard() -> io::Result<ServiceGuard> {
    guard().map(ServiceGuard)
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    PreparingCredentials,
    Sharing {
        enabled: bool,
    },
    Searching,
    Connecting,
    Connected,
    Online {
        devices: Vec<crate::Device>,
    },
    Connections {
        count: usize,
    },
    ClipboardInboxFull,
    ClipboardFileOffered,
    ClipboardFileFetching,
    ClipboardFileSent {
        bytes: usize,
    },
    ClipboardFileReceived {
        bytes: usize,
    },
    ClipboardImageOffered,
    ClipboardImageFetching,
    ClipboardImageSent {
        bytes: usize,
    },
    ClipboardImageReceived {
        bytes: usize,
    },
    ClipboardOffered {
        bytes: usize,
    },
    ClipboardFetching,
    ClipboardExpired,
    ClipboardSent {
        bytes: usize,
    },
    ClipboardReceived {
        bytes: usize,
    },
    ClipboardUnsupported,
    ClipboardRequestRejected {
        #[serde(flatten)]
        issue: ClipboardIssue,
    },
    ClipboardFailed {
        #[serde(flatten)]
        issue: ClipboardIssue,
    },
    ClipboardCancelled {
        #[serde(flatten)]
        issue: ClipboardIssue,
    },
    Retry {
        reason: Reason,
        delay_secs: u64,
    },
    Stopped,
}

#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NotFound,
    Discovery,
    Handshake,
    Disconnected,
    IdleTimeout,
    Credentials,
}

#[derive(Default)]
struct Backoff {
    failures: u32,
}

impl Backoff {
    fn next(&mut self, uptime: Duration) -> Duration {
        if uptime >= STABLE {
            self.failures = 0;
        }
        let seconds = (1u64 << self.failures).min(MAX_DELAY);
        self.failures = (self.failures + 1).min(6);
        Duration::from_secs(seconds)
    }
}

fn remaining(until: Option<Instant>, max: Duration) -> Duration {
    until.map_or(max, |end| {
        end.saturating_duration_since(Instant::now()).min(max)
    })
}

fn retry(
    limits: &Limits<'_>,
    delay: Duration,
    reason: Reason,
    emit: &mut impl FnMut(Event) -> io::Result<()>,
) -> io::Result<bool> {
    let wait = remaining(limits.until, delay);
    if limits.stop.load(Ordering::Relaxed) || wait.is_zero() {
        return Ok(false);
    }
    emit(Event::Retry {
        reason,
        delay_secs: wait.as_secs_f64().ceil() as u64,
    })?;
    let end = Instant::now() + wait;
    while !limits.stop.load(Ordering::Relaxed) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(true);
        }
        thread::sleep(left.min(Duration::from_millis(250)));
    }
    Ok(false)
}

fn daemon_event(event: SessionEvent) -> Event {
    match event {
        SessionEvent::Connected => Event::Connected,
        SessionEvent::ClipboardInboxFull => Event::ClipboardInboxFull,
        SessionEvent::ClipboardFileOffered => Event::ClipboardFileOffered,
        SessionEvent::ClipboardFileFetching => Event::ClipboardFileFetching,
        SessionEvent::ClipboardFileSent { bytes } => Event::ClipboardFileSent { bytes },
        SessionEvent::ClipboardFileReceived { bytes } => Event::ClipboardFileReceived { bytes },
        SessionEvent::ClipboardImageOffered => Event::ClipboardImageOffered,
        SessionEvent::ClipboardImageFetching => Event::ClipboardImageFetching,
        SessionEvent::ClipboardImageSent { bytes } => Event::ClipboardImageSent { bytes },
        SessionEvent::ClipboardImageReceived { bytes } => Event::ClipboardImageReceived { bytes },
        SessionEvent::ClipboardOffered { bytes } => Event::ClipboardOffered { bytes },
        SessionEvent::ClipboardFetching => Event::ClipboardFetching,
        SessionEvent::ClipboardExpired => Event::ClipboardExpired,
        SessionEvent::ClipboardSent { bytes } => Event::ClipboardSent { bytes },
        SessionEvent::ClipboardReceived { bytes } => Event::ClipboardReceived { bytes },
        SessionEvent::ClipboardUnsupported => Event::ClipboardUnsupported,
        SessionEvent::ClipboardRequestRejected(issue) => Event::ClipboardRequestRejected { issue },
        SessionEvent::ClipboardFailed(issue) => Event::ClipboardFailed { issue },
        SessionEvent::ClipboardCancelled(issue) => Event::ClipboardCancelled { issue },
    }
}

type SessionCallback<'a> = dyn FnMut(SessionEvent) -> io::Result<()> + 'a;

struct Limits<'a> {
    stop: &'a AtomicBool,
    target: ConnectionTarget<'a>,
    until: Option<Instant>,
    idle: Duration,
}

fn supervise<T, Load, Find, Connect>(
    limits: &Limits<'_>,
    clipboard: &mut Option<ClipboardSync>,
    mut load: Load,
    mut find: Find,
    mut connect: Connect,
    emit: &mut impl FnMut(Event) -> io::Result<()>,
) -> io::Result<()>
where
    Load: FnMut() -> io::Result<T>,
    Find: FnMut(&str, Duration) -> io::Result<Option<Endpoint>>,
    Connect: FnMut(
        &T,
        Endpoint,
        Lifetime,
        Option<&mut ClipboardSync>,
        &mut SessionCallback<'_>,
    ) -> anyhow::Result<ConnectionReport>,
{
    let Limits {
        target,
        until,
        idle,
        stop,
    } = *limits;
    let ConnectionTarget::Named(name) = target else {
        unreachable!("named supervisor")
    };
    let mut backoff = Backoff::default();
    let mut started = false;
    let named_peer = std::sync::OnceLock::new();
    let mut recent: Option<(Endpoint, Lease)> = None;
    let recorder = Recorder::enabled();
    let trace = Trace::new(recorder.as_ref(), 1);
    trace.log(if clipboard.is_some() {
        Kind::SyncEnabled
    } else {
        Kind::SyncDisabled
    });
    loop {
        if stop.load(Ordering::Relaxed) || remaining(until, SEARCH).is_zero() {
            break;
        }
        let creds = match load() {
            Ok(creds) => {
                started = true;
                creds
            }
            // Fail fast before the first connection or when account/authorization changed.
            Err(error) if !started || error.kind() == io::ErrorKind::PermissionDenied => {
                Fault::Credentials.error();
                return Err(error);
            }
            // A locked or briefly unavailable OS vault should not end a long-running daemon.
            Err(_) => {
                Fault::Credentials.warn();
                let delay = backoff.next(Duration::ZERO);
                if !retry(limits, delay, Reason::Credentials, emit)? {
                    break;
                }
                continue;
            }
        };
        emit(Event::Searching)?;
        trace.log(Kind::Searching);
        let previous = recent
            .take()
            .filter(|(_, lease)| lease.fresh(Instant::now()));
        let search = remaining(
            until,
            if previous.is_some() {
                Duration::from_secs(2)
            } else {
                SEARCH
            },
        );
        if search.is_zero() {
            break;
        }
        let (candidate, recovery) = match find(name, search) {
            Ok(Some(addr)) => {
                trace.log(Kind::Candidate);
                (Some(addr), None)
            }
            Ok(None) => {
                trace.log(Kind::CandidateAbsent);
                match previous {
                    Some((addr, lease))
                        if lease.matches(Network::for_peer(addr.addr), Instant::now()) =>
                    {
                        (Some(addr), Some(lease))
                    }
                    _ => (None, None),
                }
            }
            Err(_) => {
                trace.log(Kind::DiscoveryError);
                Fault::Discovery.warn();
                let delay = backoff.next(Duration::ZERO);
                if !retry(limits, delay, Reason::Discovery, emit)? {
                    break;
                }
                continue;
            }
        };
        let Some(addr) = candidate else {
            let delay = backoff.next(Duration::ZERO);
            if !retry(limits, delay, Reason::NotFound, emit)? {
                break;
            }
            continue;
        };
        if stop.load(Ordering::Relaxed) || remaining(until, SEARCH).is_zero() {
            break;
        }
        emit(Event::Connecting)?;
        trace.log(if recovery.is_some() {
            Kind::Redial
        } else {
            Kind::Dial
        });
        let network = (recovery.is_none() && addr.via_mdns())
            .then(|| Network::for_peer(addr.addr))
            .flatten();
        let mut connected = None;
        let result = {
            let mut on_event = |event: SessionEvent| {
                trace.event(&event);
                if matches!(event, SessionEvent::Connected) {
                    connected = Some(Instant::now());
                    if let Some(network) = network
                        && Network::for_peer(addr.addr) == Some(network)
                    {
                        recent = Some((addr.clone(), Lease::new(network, Instant::now())));
                    }
                    emit(Event::Online {
                        devices: vec![crate::Device {
                            name: addr.name.clone(),
                            device_type: addr.kind.0,
                        }],
                    })?;
                }
                emit(daemon_event(event))
            };
            connect(
                &creds,
                addr.clone(),
                Lifetime::Persistent {
                    until,
                    idle,
                    stop,
                    gate: None,
                    recovery,
                    named_peer: Some(&named_peer),
                    trace,
                },
                clipboard.as_mut(),
                &mut on_event,
            )
        };
        trace.finish(
            stop.load(Ordering::Relaxed) || until.is_some_and(|end| Instant::now() >= end),
            connected.is_some(),
            result.is_ok(),
        );
        let reason = match result {
            Ok(_) => Reason::IdleTimeout,
            Err(_) if connected.is_some() => {
                Fault::Disconnected.warn();
                Reason::Disconnected
            }
            Err(_) => {
                Fault::Handshake.warn();
                Reason::Handshake
            }
        };
        let delay = backoff.next(connected.map_or(Duration::ZERO, |t| t.elapsed()));
        if !retry(limits, delay, reason, emit)? {
            break;
        }
    }
    emit(Event::Stopped)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClipboardMode {
    Off,
    Short,
    Long,
    Images { long_text: bool },
}

#[derive(Clone)]
pub struct ClipboardOptions {
    required_scope: Option<[u8; 32]>,
    mode: ClipboardMode,
    files: Option<std::path::PathBuf>,
}

impl<T: Into<ClipboardMode>> From<T> for ClipboardOptions {
    fn from(value: T) -> Self {
        value.into().with_files(None)
    }
}

impl ClipboardMode {
    pub fn with_files(self, files: Option<std::path::PathBuf>) -> ClipboardOptions {
        ClipboardOptions {
            mode: self,
            files,
            required_scope: None,
        }
    }
    pub fn with_images(self, enabled: bool) -> Self {
        if self == Self::Off {
            return self;
        }
        let long_text = matches!(self, Self::Long | Self::Images { long_text: true });
        if enabled {
            Self::Images { long_text }
        } else {
            Self::new(true, long_text)
        }
    }
    pub fn new(enabled: bool, long_text: bool) -> Self {
        match (enabled, long_text) {
            (false, _) => Self::Off,
            (true, false) => Self::Short,
            (true, true) => Self::Long,
        }
    }
}

impl From<bool> for ClipboardMode {
    fn from(enabled: bool) -> Self {
        Self::new(enabled, false)
    }
}

/// Pass `ConnectionTarget::Auto` or `None` to connect to all authenticated devices.
/// An empty or whitespace-only name is always rejected.
/// `timeout` bounds the entire run, not just the discovery phase.
pub fn run<'a>(
    target: impl Into<ConnectionTarget<'a>>,
    timeout: Option<Duration>,
    idle: Duration,
    sync_clipboard: impl Into<ClipboardOptions>,
    emit: impl FnMut(Event) -> io::Result<()>,
) -> io::Result<()> {
    run_controlled(
        target,
        timeout,
        idle,
        sync_clipboard,
        &AtomicBool::new(false),
        emit,
    )
}

/// Cooperatively stop discovery, retry waits and active sessions when `stop` is set.
pub fn run_controlled<'a>(
    target: impl Into<ConnectionTarget<'a>>,
    timeout: Option<Duration>,
    idle: Duration,
    sync_clipboard: impl Into<ClipboardOptions>,
    stop: &AtomicBool,
    emit: impl FnMut(Event) -> io::Result<()>,
) -> io::Result<()> {
    run_controlled_ready(target, timeout, idle, sync_clipboard, stop, || Ok(()), emit)
}

/// Like `run_controlled`, but calls `ready` after acquiring the instance lock
/// and before credential lookup or discovery, so callers can expose their
/// control endpoint during the entire lifetime of the guarded daemon.
pub fn run_controlled_ready<'a>(
    target: impl Into<ConnectionTarget<'a>>,
    timeout: Option<Duration>,
    idle: Duration,
    sync_clipboard: impl Into<ClipboardOptions>,
    stop: &AtomicBool,
    ready: impl FnOnce() -> io::Result<()>,
    mut emit: impl FnMut(Event) -> io::Result<()>,
) -> io::Result<()> {
    let target = target.into();
    if matches!(target, ConnectionTarget::Named(name) if name.trim().is_empty())
        || !(Duration::from_secs(*IDLE_SECONDS.start())..=Duration::from_secs(*IDLE_SECONDS.end()))
            .contains(&idle)
    {
        return Err(io::Error::other("请指定设备广播名称和 10–600 秒的空闲超时"));
    }
    let _guard = guard()?;
    ready()?;
    let until = timeout
        .map(|duration| {
            Instant::now()
                .checked_add(duration)
                .ok_or_else(|| io::Error::other("运行时长过大"))
        })
        .transpose()?;
    let options = sync_clipboard.into();
    let limits = Limits {
        target,
        until,
        idle,
        stop,
    };
    let Some(mut cache) = credentials::Cache::start(_guard.try_clone()?, &limits, &mut emit)?
    else {
        return emit(Event::Stopped);
    };
    let options = options.resolve(cache.sharing, &mut emit)?;
    if target == ConnectionTarget::Auto {
        return automatic::run(&limits, options, &mut emit, cache);
    }
    let sharing = cache.sharing;
    supervise(
        &limits,
        &mut options.open()?,
        || cache.current(),
        |name, timeout| {
            let window = if until.is_some() {
                timeout / 2
            } else {
                timeout
            };
            crate::find_until(name, window, &|| stop.load(Ordering::Relaxed))
        },
        |creds, addr, mut lifetime, clipboard, on_event| {
            if let Lifetime::Persistent {
                recovery: Some(lease),
                ..
            } = &mut lifetime
            {
                lease.sharing = sharing;
            }
            exchange(creds, addr, lifetime, clipboard, on_event)
        },
        &mut emit,
    )
}

impl ClipboardOptions {
    pub fn require_approval(mut self, scope: [u8; 32]) -> Self {
        self.required_scope = Some(scope);
        self
    }

    fn resolve(
        self,
        grant: Option<[u8; 32]>,
        emit: &mut impl FnMut(Event) -> io::Result<()>,
    ) -> io::Result<Self> {
        if self.required_scope.is_some() && self.mode != ClipboardMode::Off {
            let enabled = self.required_scope == grant;
            emit(Event::Sharing { enabled })?;
            if !enabled {
                return Ok(false.into());
            }
        }
        Ok(self)
    }

    fn open(self) -> io::Result<Option<ClipboardSync>> {
        let ClipboardOptions { mode, files, .. } = self;
        Ok(match mode {
            ClipboardMode::Off => None,
            ClipboardMode::Images { long_text } => {
                Some(ClipboardSync::standby(long_text, true, files)?)
            }
            mode => Some(ClipboardSync::standby(
                mode == ClipboardMode::Long,
                false,
                files,
            )?),
        })
    }
}

#[cfg(test)]
#[path = "lyra/daemon/tests.rs"]
mod tests;
