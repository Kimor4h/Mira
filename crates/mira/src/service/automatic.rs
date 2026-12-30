//! One discovery loop, independent authenticated sessions and per-device backoff.
#[cfg(test)]
mod tests;
use super::*;
use crate::discovery::{Candidates, Signals, monitor};
use p256::ecdsa::VerifyingKey;
use std::net::SocketAddr;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU8, Ordering},
};
use std::{collections::BTreeMap, sync::mpsc};

use crate::discovery::DeviceId as Id;
const MAX_HANDSHAKES: usize = 4;
const MAX_SESSIONS: usize = 16;

const HANDSHAKING: u8 = 0;
const AUTHENTICATED: u8 = 1;
const CANCELLED: u8 = 2;
const STOPPED: u8 = 3;

struct AttemptState {
    phase: AtomicU8,
    stop: AtomicBool,
}

impl AttemptState {
    fn new() -> Self {
        Self {
            phase: AtomicU8::new(HANDSHAKING),
            stop: AtomicBool::new(false),
        }
    }

    fn try_authenticate(&self) -> bool {
        self.phase
            .compare_exchange(
                HANDSHAKING,
                AUTHENTICATED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn try_cancel_handshake(&self) -> bool {
        if self
            .phase
            .compare_exchange(HANDSHAKING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.stop.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    fn stop(&self) {
        self.phase.store(STOPPED, Ordering::Release);
        self.stop.store(true, Ordering::Release);
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct ProbeClaim {
    claimed: AtomicBool,
    decision: Mutex<ProbeDecision>,
}

#[derive(Default)]
struct ProbeDecision {
    winner: Option<u64>,
    aborted: bool,
}

impl ProbeClaim {
    fn is_claimed(&self) -> bool {
        self.claimed.load(Ordering::Acquire)
    }

    fn try_claim(&self, generation: u64, state: &AttemptState) -> bool {
        let mut decision = self.decision.lock().unwrap_or_else(|e| e.into_inner());
        if decision.winner.is_some() || decision.aborted {
            return false;
        }
        if !state.try_authenticate() {
            return false;
        }
        decision.winner = Some(generation);
        self.claimed.store(true, Ordering::Release);
        true
    }

    fn abort(&self) {
        let mut decision = self.decision.lock().unwrap_or_else(|e| e.into_inner());
        decision.aborted = true;
        self.claimed.store(true, Ordering::Release);
    }

    #[cfg(test)]
    fn winner(&self) -> Option<u64> {
        self.decision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .winner
    }
}

struct Attempt {
    generation: u64,
    endpoint: Endpoint,
    connected: Option<Instant>,
    fallback: bool,
    stale_network: bool,
    state: Arc<AttemptState>,
}

struct Launch {
    id: Id,
    generation: u64,
    endpoint: Endpoint,
    state: Arc<AttemptState>,
}

struct Cooldown {
    until: Instant,
    backoff: Backoff,
    last_addr: SocketAddr,
    last_via_mdns: bool,
    last_authenticated: bool,
    mdns_upgraded: bool,
}

impl Cooldown {
    fn bypass_for_mdns(&self, endpoint: &Endpoint) -> bool {
        !self.mdns_upgraded
            && !self.last_authenticated
            && !self.last_via_mdns
            && endpoint.via_mdns()
            && endpoint.addr != self.last_addr
    }

    fn blocks(&self, endpoint: &Endpoint, now: Instant) -> bool {
        now < self.until && !self.bypass_for_mdns(endpoint)
    }
}

struct Recent {
    endpoint: Endpoint,
    peer: VerifyingKey,
    lease: Lease,
}

#[derive(Clone, Copy)]
enum Browse {
    Gap,
    Failed,
    Observing { first: Instant },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Searching,
    Connecting,
    Connected,
    Retry,
    PreparingCredentials,
}

#[derive(Default)]
struct Pool {
    next_generation: u64,
    active: BTreeMap<Id, Attempt>,
    recent: BTreeMap<Id, Recent>,
    cooldown: BTreeMap<Id, Cooldown>,
}

impl Pool {
    fn network_changed(&mut self) {
        self.recent.clear();
        self.cooldown.clear();
        self.active.retain(|_, attempt| {
            if attempt.connected.is_some() || !attempt.state.try_cancel_handshake() {
                attempt.stale_network = true;
                true
            } else {
                false
            }
        });
    }

    fn cancel_all(&self) {
        for attempt in self.active.values() {
            attempt.state.stop();
        }
    }

    fn cancel_attempt(&mut self, id: Id, generation: u64) {
        if self.is_current(id, generation)
            && let Some(attempt) = self.active.get(&id)
            && attempt.state.try_cancel_handshake()
        {
            self.active.remove(&id);
        }
    }

    fn is_connected(&self, id: Id, generation: u64) -> bool {
        self.active
            .get(&id)
            .is_some_and(|attempt| attempt.generation == generation && attempt.connected.is_some())
    }

    fn is_current(&self, id: Id, generation: u64) -> bool {
        self.active
            .get(&id)
            .is_some_and(|attempt| attempt.generation == generation)
    }

    fn connected(&self) -> usize {
        self.active
            .values()
            .filter(|a| a.connected.is_some())
            .count()
    }

    fn online(&self) -> Event {
        Event::Online {
            devices: self
                .active
                .values()
                .filter(|a| a.connected.is_some())
                .map(|a| crate::Device {
                    name: a.endpoint.name.clone(),
                    device_type: a.endpoint.kind.0,
                })
                .collect(),
        }
    }

    fn admit(&mut self, id: Id, endpoint: &Endpoint, now: Instant) -> Option<Launch> {
        let addr = endpoint.addr;
        if self
            .active
            .iter()
            .any(|(other, attempt)| *other != id && attempt.endpoint.addr == addr)
        {
            return None;
        }
        if let Some(existing) = self.active.get(&id) {
            let supersede = existing.connected.is_none()
                && !existing.endpoint.via_mdns()
                && endpoint.via_mdns()
                && existing.endpoint.addr != addr;
            if !supersede || !existing.state.try_cancel_handshake() {
                return None;
            }
            self.active.remove(&id);
        } else {
            if self.active.len() >= MAX_SESSIONS
                || self.active.len() - self.connected() >= MAX_HANDSHAKES
                || self
                    .cooldown
                    .get(&id)
                    .is_some_and(|entry| entry.blocks(endpoint, now))
            {
                return None;
            }
            if let Some(entry) = self.cooldown.get_mut(&id)
                && now < entry.until
                && entry.bypass_for_mdns(endpoint)
            {
                entry.mdns_upgraded = true;
            }
        }
        self.next_generation += 1;
        let generation = self.next_generation;
        let state = Arc::new(AttemptState::new());
        self.active.insert(
            id,
            Attempt {
                generation,
                endpoint: endpoint.clone(),
                connected: None,
                fallback: false,
                stale_network: false,
                state: Arc::clone(&state),
            },
        );
        Some(Launch {
            id,
            generation,
            endpoint: endpoint.clone(),
            state,
        })
    }

    fn schedule(&mut self, candidates: Candidates, now: Instant) -> Vec<Launch> {
        self.cooldown.retain(|id, entry| {
            entry.until > now
                || candidates.contains_key(id)
                || self.active.contains_key(id)
                || self.recent.contains_key(id)
        });
        // New arrivals precede retries. Among retries, serve the longest waiting first.
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        candidates.sort_by_key(|(id, endpoint)| {
            self.cooldown.get(id).map(|entry| {
                if entry.bypass_for_mdns(endpoint) {
                    now
                } else {
                    entry.until
                }
            })
        });
        candidates
            .into_iter()
            .filter_map(|(id, addr)| self.admit(id, &addr, now))
            .collect()
    }

    fn authenticated(
        &mut self,
        id: Id,
        generation: u64,
        peer: VerifyingKey,
        network: Option<Network>,
        now: Instant,
    ) -> bool {
        let Some(attempt) = self
            .active
            .get_mut(&id)
            .filter(|attempt| attempt.generation == generation && attempt.connected.is_none())
        else {
            return false;
        };
        attempt.connected = Some(now);
        // Only a fresh mDNS dial on the current network may mint a ticket.
        if !attempt.fallback
            && !attempt.stale_network
            && attempt.endpoint.via_mdns()
            && let Some(network) = network
            && self.recent.len() < MAX_SESSIONS
        {
            self.recent.insert(
                id,
                Recent {
                    endpoint: attempt.endpoint.clone(),
                    peer,
                    lease: Lease::new(network, now),
                },
            );
        }
        true
    }

    fn after_discovery(
        &mut self,
        browse: Browse,
        candidates: &Candidates,
        now: Instant,
        network: impl Fn(std::net::SocketAddr) -> Option<Network>,
    ) -> Option<(Launch, Recent)> {
        match browse {
            Browse::Failed => self.recent.clear(),
            Browse::Gap => self
                .recent
                .retain(|_, hint| hint.lease.matches(network(hint.endpoint.addr), now)),
            // The first snapshot precedes delivery of any browse events. Fresh
            // candidates can dial immediately, but absence isn't reliable yet.
            Browse::Observing { first } => {
                return self.recover(
                    candidates,
                    now,
                    network,
                    now.saturating_duration_since(first) >= Duration::from_secs(2),
                );
            }
        }
        None
    }

    fn recover(
        &mut self,
        candidates: &Candidates,
        now: Instant,
        network: impl Fn(std::net::SocketAddr) -> Option<Network>,
        ready: bool,
    ) -> Option<(Launch, Recent)> {
        self.recent.retain(|id, recent| {
            recent.lease.fresh(now)
                && candidates.iter().all(|(other, endpoint)| {
                    if other == id {
                        // Backoff leaves no active attempt. A fresh handshake
                        // admitted by schedule supersedes the old hint.
                        endpoint.addr == recent.endpoint.addr
                            && self.active.get(id).is_none_or(|a| a.connected.is_some())
                    } else {
                        endpoint.addr != recent.endpoint.addr
                    }
                })
        });
        if !ready
            || self
                .active
                .values()
                .any(|a| a.fallback && a.connected.is_none())
        {
            return None;
        }
        if self.active.len() >= MAX_SESSIONS
            || self.active.len() - self.connected() >= MAX_HANDSHAKES
        {
            return None;
        }
        let id = *self.recent.keys().find(|id| {
            !candidates.contains_key(id)
                && !self.active.contains_key(id)
                && self.cooldown.get(id).is_none_or(|entry| entry.until <= now)
        })?;
        let hint = self.recent.remove(&id)?;
        if !hint.lease.matches(network(hint.endpoint.addr), now) {
            return None;
        }
        let launch = self.admit(id, &hint.endpoint, now)?;
        self.active.get_mut(&id).unwrap().fallback = true;
        Some((launch, hint))
    }

    fn finish(&mut self, id: Id, generation: u64, idle: bool, now: Instant) -> Option<Event> {
        if !self.is_current(id, generation) {
            return None;
        }
        let attempt = self.active.remove(&id).unwrap();
        let entry = self.cooldown.entry(id).or_insert_with(|| Cooldown {
            until: now,
            backoff: Backoff::default(),
            last_addr: attempt.endpoint.addr,
            last_via_mdns: attempt.endpoint.via_mdns(),
            last_authenticated: attempt.connected.is_some(),
            mdns_upgraded: false,
        });
        let delay = entry.backoff.next(
            attempt
                .connected
                .map_or(Duration::ZERO, |t| now.saturating_duration_since(t)),
        );
        entry.until = now + delay;
        entry.last_addr = attempt.endpoint.addr;
        entry.last_via_mdns = attempt.endpoint.via_mdns();
        entry.last_authenticated = attempt.connected.is_some();
        entry.mdns_upgraded = false;
        let reason = if attempt.connected.is_none() {
            Fault::Handshake.warn();
            Reason::Handshake
        } else if idle {
            Reason::IdleTimeout
        } else {
            Fault::Disconnected.warn();
            Reason::Disconnected
        };
        Some(Event::Retry {
            reason,
            delay_secs: delay.as_secs(),
        })
    }
}

pub(crate) fn probe(
    creds: &Credentials,
    search: Duration,
    hold: Duration,
) -> io::Result<ConnectionReport> {
    probe_with(creds, search, hold, |stopped, update| {
        monitor(search, stopped, update)
    })
}

fn probe_with(
    creds: &Credentials,
    search: Duration,
    hold: Duration,
    observe: impl FnOnce(&dyn Fn() -> bool, &mut MonitorTick<'_>) -> io::Result<()>,
) -> io::Result<ConnectionReport> {
    let until = Instant::now()
        .checked_add(search)
        .ok_or_else(|| io::Error::other("搜索时长过大"))?;
    let claim = ProbeClaim::default();
    let (tx, rx) = mpsc::channel::<(Id, u64)>();
    let (winner, report) = mpsc::channel();
    let mut pool = Pool::default();
    let stopped = || claim.is_claimed() || Instant::now() >= until;
    thread::scope(|scope| {
        let result = observe(&stopped, &mut |candidates, signals| {
            for (id, generation) in rx.try_iter() {
                pool.finish(id, generation, false, Instant::now());
            }
            if signals.network_changed {
                pool.network_changed();
            }
            if stopped() {
                return Ok(true);
            }
            for launch in pool.schedule(candidates, Instant::now()) {
                if stopped() {
                    pool.cancel_attempt(launch.id, launch.generation);
                    continue;
                }
                let tx = tx.clone();
                let winner = winner.clone();
                let claim = &claim;
                thread::Builder::new().spawn_scoped(scope, move || {
                    let lifetime = Lifetime::AutoProbe {
                        until,
                        hold,
                        claimed: &claim.claimed,
                        cancel: &launch.state.stop,
                    };
                    let mut won = false;
                    let result = exchange(creds, launch.endpoint, lifetime, None, |event| {
                        if matches!(event, SessionEvent::Connected) {
                            won = claim.try_claim(launch.generation, &launch.state);
                            if !won {
                                return Err(io::Error::other("已有设备完成认证或握手已取消"));
                            }
                        }
                        Ok(())
                    });
                    if won {
                        let _ = winner.send(result.map_err(io::Error::other));
                    } else {
                        let _ = tx.send((launch.id, launch.generation));
                    }
                })?;
            }
            Ok(stopped())
        });
        // The winner continues its hold. Other handshakes stop on their next tick.
        if result.is_err() {
            claim.abort();
            pool.cancel_all();
        }
        result
    })?;
    report.try_recv().unwrap_or_else(|_| {
        Err(io::Error::other(
            "未发现可认证的同账号设备，请检查局域网和设备互联",
        ))
    })
}

enum Update {
    Authenticated(VerifyingKey, Option<Network>, Instant),
    Session(Event),
    Finished(bool),
}

pub(super) fn run(
    limits: &Limits<'_>,
    options: ClipboardOptions,
    emit: &mut impl FnMut(Event) -> io::Result<()>,
    initial: credentials::Cache,
) -> io::Result<()> {
    run_with(
        limits,
        options,
        emit,
        initial,
        Recorder::enabled().as_ref(),
        |duration, stopped, update| monitor(duration, stopped, update),
    )
}

type MonitorTick<'a> = dyn FnMut(Candidates, Signals) -> io::Result<bool> + 'a;

fn run_with(
    limits: &Limits<'_>,
    options: ClipboardOptions,
    emit: &mut impl FnMut(Event) -> io::Result<()>,
    mut cache: credentials::Cache,
    recorder: Option<&Recorder>,
    mut observe: impl FnMut(Duration, &dyn Fn() -> bool, &mut MonitorTick<'_>) -> io::Result<()>,
) -> io::Result<()> {
    let mut surface = Surface::Searching;
    let mut slots = standby::Slots::default();
    let discovery = Trace::new(recorder, 0);
    discovery.log(if options.mode == ClipboardMode::Off {
        Kind::SyncDisabled
    } else {
        Kind::SyncEnabled
    });
    let shared_clipboard = options.open()?;
    let mut pool = Pool::default();
    let (tx, rx) = mpsc::channel::<(Id, u64, Update)>();
    let stopped =
        || limits.stop.load(Ordering::Relaxed) || remaining(limits.until, SEARCH).is_zero();
    emit(Event::Searching)?;
    thread::scope(|scope| {
        let result = (|| {
            let mut tick = |candidates: Candidates,
                            browse: Browse,
                            signals: Signals|
             -> io::Result<bool> {
                let drain_updates = |pool: &mut Pool,
                                     surface: &mut Surface,
                                     emit: &mut dyn FnMut(Event) -> io::Result<()>|
                 -> io::Result<()> {
                    for (id, generation, update) in rx.try_iter() {
                        match update {
                            Update::Authenticated(peer, network, at) => {
                                if pool.authenticated(id, generation, peer, network, at) {
                                    *surface = Surface::Connected;
                                    emit(pool.online())?;
                                    if pool.connected() == 1 {
                                        emit(Event::Connected)?;
                                    } else {
                                        emit(Event::Connections {
                                            count: pool.connected(),
                                        })?;
                                    }
                                }
                            }
                            Update::Session(event) => {
                                if pool.is_connected(id, generation) {
                                    emit(event)?;
                                }
                            }
                            Update::Finished(idle) => {
                                let previous = pool.connected();
                                if let Some(retry) =
                                    pool.finish(id, generation, idle, Instant::now())
                                {
                                    if pool.connected() != previous {
                                        emit(pool.online())?;
                                    }
                                    if pool.connected() == 0 {
                                        *surface = Surface::Retry;
                                        emit(retry)?;
                                    } else if pool.connected() != previous {
                                        *surface = Surface::Connected;
                                        emit(Event::Connections {
                                            count: pool.connected(),
                                        })?;
                                    }
                                }
                            }
                        }
                    }
                    Ok(())
                };
                if signals.ble_hint {
                    discovery.log(Kind::BleHint);
                }
                drain_updates(&mut pool, &mut surface, emit)?;
                if signals.network_changed {
                    discovery.log(Kind::NetworkChange);
                    pool.network_changed();
                    drain_updates(&mut pool, &mut surface, emit)?;
                }
                if let Some(recorder) = recorder
                    && matches!(browse, Browse::Observing { .. })
                {
                    slots.observe(recorder, &candidates, |id| {
                        pool.active.contains_key(id)
                            || pool.cooldown.contains_key(id)
                            || pool.recent.contains_key(id)
                    });
                }
                if stopped() {
                    return Ok(true);
                }
                let now = Instant::now();
                let current = match cache.current() {
                    Ok(current) => current,
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        return Err(error);
                    }
                    Err(_) => {
                        pool.recent.clear();
                        if pool.connected() == 0 && surface != Surface::PreparingCredentials {
                            surface = Surface::PreparingCredentials;
                            emit(Event::PreparingCredentials)?;
                        }
                        return Ok(false);
                    }
                };
                let fresh = pool.schedule(candidates.clone(), now);
                let fallback = pool.after_discovery(browse, &candidates, now, Network::for_peer);
                let attempts: Vec<_> = fresh
                    .into_iter()
                    .map(|launch| (launch, None))
                    .chain(fallback.map(|(launch, hint)| (launch, Some((hint.peer, hint.lease)))))
                    .collect();
                for (launch, recovery) in attempts {
                    if pool.connected() == 0 && surface != Surface::Connecting {
                        surface = Surface::Connecting;
                        emit(Event::Connecting)?;
                    }
                    let creds = current.clone();
                    let tx = tx.clone();
                    let trace = slots.dial(recorder, &launch.id);
                    let sharing = cache.sharing;
                    let mut clipboard = shared_clipboard.as_ref().map(ClipboardSync::fork);
                    thread::Builder::new().spawn_scoped(scope, move || {
                        let mut connected = false;
                        let pin = OnceLock::new();
                        if let Some((peer, _)) = recovery {
                            let _ = pin.set(peer);
                        }
                        let remote = launch.endpoint.addr;
                        let network = (recovery.is_none() && launch.endpoint.via_mdns())
                            .then(|| Network::for_peer(remote))
                            .flatten();
                        let lifetime = Lifetime::Persistent {
                            trace,
                            recovery: recovery.map(|(_, mut lease)| {
                                lease.sharing = sharing;
                                lease
                            }),
                            named_peer: Some(&pin),
                            until: limits.until,
                            idle: limits.idle,
                            stop: &launch.state.stop,
                        };
                        let result = exchange(
                            &creds,
                            launch.endpoint,
                            lifetime,
                            clipboard.as_mut(),
                            |event| {
                                let update = if matches!(event, SessionEvent::Connected) {
                                    if !launch.state.try_authenticate() {
                                        return Err(io::Error::other("握手已取消"));
                                    }
                                    trace.event(&event);
                                    connected = true;
                                    let verified = pin
                                        .get()
                                        .ok_or_else(|| io::Error::other("缺少设备身份证明"))?;
                                    Update::Authenticated(
                                        *verified,
                                        network.filter(|n| Network::for_peer(remote) == Some(*n)),
                                        Instant::now(),
                                    )
                                } else {
                                    if launch.state.is_stopped() {
                                        return Err(io::Error::other("会话已停止"));
                                    }
                                    trace.event(&event);
                                    Update::Session(daemon_event(event))
                                };
                                tx.send((launch.id, launch.generation, update))
                                    .map_err(io::Error::other)
                            },
                        );
                        trace.finish(
                            launch.state.is_stopped() || stopped(),
                            connected,
                            result.is_ok(),
                        );
                        let _ = tx.send((
                            launch.id,
                            launch.generation,
                            Update::Finished(result.is_ok()),
                        ));
                    })?;
                }
                if pool.connected() == 0 {
                    if !pool.active.is_empty() {
                        if surface != Surface::Connecting {
                            surface = Surface::Connecting;
                            emit(Event::Connecting)?;
                        }
                    } else if matches!(surface, Surface::Connecting | Surface::PreparingCredentials)
                        || (surface == Surface::Retry
                            && pool.cooldown.is_empty()
                            && pool.recent.is_empty())
                    {
                        surface = Surface::Searching;
                        emit(Event::Searching)?;
                    }
                }
                Ok(false)
            };
            // Keep sessions alive when interfaces disappear or mDNS needs restarting.
            while !stopped() {
                let mut failure = None;
                let mut first_snapshot = None;
                let result = observe(
                    remaining(limits.until, Duration::from_secs(300)),
                    &stopped,
                    &mut |candidates, signals| {
                        if signals.network_changed {
                            first_snapshot = None;
                        }
                        match tick(
                            candidates,
                            Browse::Observing {
                                first: *first_snapshot.get_or_insert_with(Instant::now),
                            },
                            signals,
                        ) {
                            Ok(done) => Ok(done),
                            Err(error) => {
                                failure = Some(error);
                                Ok(true)
                            }
                        }
                    },
                );
                if let Some(error) = failure {
                    return Err(error);
                }
                if !stopped() {
                    discovery.log(if result.is_err() {
                        Kind::DiscoveryError
                    } else {
                        Kind::DiscoveryRestart
                    });
                }
                if result.is_err() {
                    Fault::Discovery.warn();
                }
                let gap = if result.is_err() {
                    Browse::Failed
                } else {
                    Browse::Gap
                };
                for _ in 0..5 {
                    if stopped() || tick(Candidates::new(), gap, Signals::default())? {
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
            }
            Ok(())
        })();
        pool.cancel_all();
        result
    })?;
    emit(Event::Stopped)
}
