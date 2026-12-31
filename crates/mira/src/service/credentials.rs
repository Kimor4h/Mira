//! Keep blocking vault and enrollment calls off the discovery and session threads.
use super::*;
use crate::account::cert::Prepared;
use std::{
    sync::{Arc, mpsc},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
mod tests;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn renewal_delay(expires: u64, time: u64) -> Duration {
    let left = expires.saturating_sub(time);
    // Renew five minutes early. A server returning the same certificate must
    // not cause a busy loop, even for certificates with short lifetimes.
    Duration::from_secs(if left > 300 {
        left - 300
    } else {
        left.clamp(1, 30)
    })
}

enum Update {
    Loaded(Box<Prepared>),
    Retry(Duration),
    Fatal(io::Error),
}

fn maintain(
    tx: mpsc::Sender<Update>,
    stop: mpsc::Receiver<()>,
    mut load: impl FnMut(bool) -> io::Result<Prepared>,
) {
    let mut renew = false;
    let mut backoff = Backoff::default();
    loop {
        let (message, wait) = match load(renew) {
            Ok(prepared) => {
                renew = true;
                backoff = Backoff::default();
                let delay = renewal_delay(prepared.expires, now());
                (Update::Loaded(Box::new(prepared)), delay)
            }
            Err(error)
                if !renew
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                    ) =>
            {
                let _ = tx.send(Update::Fatal(error));
                return;
            }
            Err(_) => {
                Fault::Credentials.warn();
                let delay = backoff.next(Duration::ZERO);
                (Update::Retry(delay), delay)
            }
        };
        if tx.send(message).is_err()
            || !matches!(
                stop.recv_timeout(wait),
                Err(mpsc::RecvTimeoutError::Timeout)
            )
        {
            return;
        }
    }
}

pub(super) struct Cache {
    credentials: Arc<Credentials>,
    expires: u64,
    pub sharing: Option<[u8; 32]>,
    updates: mpsc::Receiver<Update>,
    _stop: mpsc::Sender<()>,
}

impl Cache {
    pub fn start(
        guard: File,
        limits: &Limits<'_>,
        emit: &mut impl FnMut(Event) -> io::Result<()>,
    ) -> io::Result<Option<Self>> {
        let (tx, updates) = mpsc::channel();
        let (cancel, stop) = mpsc::channel();
        // Retain the identity lock during any in-flight vault write, including
        // when a library caller stops the service while an HTTP call is pending.
        thread::Builder::new()
            .name("mira-certificates".into())
            .spawn(move || {
                let _guard = guard;
                maintain(tx, stop, |renew| {
                    if renew {
                        Credentials::renew()
                    } else {
                        Credentials::prepare()
                    }
                });
            })?;
        let started = Instant::now();
        let mut waiting = false;
        while !limits.stop.load(Ordering::Relaxed) {
            let wait = remaining(limits.until, Duration::from_millis(150));
            if wait.is_zero() {
                break;
            }
            match updates.recv_timeout(wait) {
                Ok(Update::Loaded(prepared)) => {
                    return Ok(Some(Self::new(*prepared, updates, cancel)));
                }
                Ok(Update::Fatal(error)) => return Err(error),
                Ok(Update::Retry(delay)) => {
                    waiting = true;
                    emit(Event::Retry {
                        reason: Reason::Credentials,
                        delay_secs: delay.as_secs(),
                    })?;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !waiting && started.elapsed() >= Duration::from_secs(2) {
                        waiting = true;
                        emit(Event::PreparingCredentials)?;
                    }
                }
                Err(_) => return Err(io::Error::other("凭据维护线程已退出")),
            }
        }
        Ok(None)
    }

    fn new(prepared: Prepared, updates: mpsc::Receiver<Update>, stop: mpsc::Sender<()>) -> Self {
        Self {
            credentials: Arc::new(prepared.credentials),
            expires: prepared.expires,
            sharing: prepared.sharing,
            updates,
            _stop: stop,
        }
    }

    #[cfg(test)]
    pub fn simulated(credentials: Credentials) -> Self {
        Self::new(
            Prepared {
                credentials,
                expires: u64::MAX,
                sharing: None,
            },
            mpsc::channel().1,
            mpsc::channel().0,
        )
    }

    #[cfg(test)]
    pub fn simulated_expired(credentials: Credentials) -> Self {
        Self::new(
            Prepared {
                credentials,
                expires: 0,
                sharing: None,
            },
            mpsc::channel().1,
            mpsc::channel().0,
        )
    }

    pub fn current(&mut self) -> io::Result<Arc<Credentials>> {
        for update in self.updates.try_iter() {
            if let Update::Loaded(next) = update {
                if self.credentials.uid != next.credentials.uid
                    || self.credentials.did != next.credentials.did
                    || self.sharing != next.sharing
                {
                    self.expires = 0;
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "账号或授权已变化，请重新启动服务",
                    ));
                }
                self.credentials = Arc::new(next.credentials);
                self.expires = next.expires;
            }
        }
        if now() >= self.expires {
            return Err(io::Error::other("证书已过期，等待续期"));
        }
        Ok(self.credentials.clone())
    }
}
