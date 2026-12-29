//! Per-session synchronization, echo suppression and staged transfers.
#[cfg(test)]
use super::backend::{Backend, ClipboardError, Write, replace_checked};
use super::{
    Pending, PendingFile, Picture, Stamp,
    files::{self, FileData, Folder},
    hash_text,
    worker::{LocalChange, LocalClipboard, Request, pause_if_busy, spawn_task},
};
use crate::clipboard_data::{MAX_INLINE_TEXT, MAX_TEXT, valid_text};
#[cfg(test)]
use std::path::Path;
use std::{
    collections::VecDeque,
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Debug, PartialEq)]
pub enum Outgoing {
    Cleared,
    File {
        name: String,
        digest: [u8; 32],
        sequence: u8,
    },
    Image {
        digest: [u8; 32],
        sequence: u8,
    },
    Send {
        text: String,
        sequence: u8,
    },
    Unsupported,
    Unavailable,
}

pub(super) const RECENT_SENT: usize = 16;
const ECHO_WINDOW: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub(super) struct SyncState {
    last_hash: Option<([u8; 32], Instant)>,
    last_file: Option<([u8; 32], PathBuf)>,
    sent: VecDeque<([u8; 32], Instant)>,
    sequence: u8,
    limit: usize,
}

impl SyncState {
    pub(super) fn new(sequence: u8) -> Self {
        Self {
            last_hash: None,
            last_file: None,
            sent: VecDeque::with_capacity(RECENT_SENT),
            sequence: sequence.clamp(1, 127),
            limit: MAX_INLINE_TEXT,
        }
    }

    fn next_sequence(&mut self) -> u8 {
        self.sequence = (self.sequence % 127) + 1;
        self.sequence
    }

    pub(super) fn was_sent_recently(&self, hash: &[u8; 32]) -> bool {
        self.sent
            .iter()
            .any(|(digest, at)| digest == hash && at.elapsed() < ECHO_WINDOW)
    }
    fn recent(&self, hash: &[u8; 32]) -> bool {
        self.last_hash
            .is_some_and(|(digest, at)| digest == *hash && at.elapsed() < ECHO_WINDOW)
    }
    pub(super) fn remember_sent(&mut self, hash: [u8; 32]) {
        self.last_hash = Some((hash, Instant::now()));
        self.last_file = None;
        if let Some(index) = self.sent.iter().position(|(existing, _)| *existing == hash) {
            self.sent.remove(index);
        } else if self.sent.len() == RECENT_SENT {
            self.sent.pop_front();
        }
        self.sent.push_back((hash, Instant::now()));
    }

    pub(super) fn accepts_remote(&self, hash: &[u8; 32]) -> bool {
        if self.was_sent_recently(hash) {
            return false;
        }
        if self.recent(hash) {
            // A received file removed by the user is no longer a delivered
            // payload. Allow a genuinely new transfer of the same bytes.
            let deleted_file = self
                .last_file
                .as_ref()
                .is_some_and(|(digest, path)| digest == hash && !path.exists());
            return deleted_file;
        }
        true
    }

    pub(super) fn remember(&mut self, text: &str) {
        self.last_hash = Some((hash_text(text), Instant::now()));
        self.last_file = None;
    }

    pub(super) fn outgoing(&mut self, text: String) -> Option<Outgoing> {
        let hash = hash_text(&text);
        if self.recent(&hash) {
            return None;
        }
        if text.len() > self.limit || !valid_text(&text) {
            return Some(Outgoing::Unsupported);
        }
        // Only a successfully queued body can cause a remote echo. The worker
        // already suppresses unchanged local content while an offer is pending.
        self.last_hash = None;
        let sequence = self.next_sequence();
        Some(Outgoing::Send { text, sequence })
    }
}

/// Tracks only digests for clipboard echo suppression, never a content history.
pub struct ClipboardSync {
    session: u64,
    folder: Option<Folder>,
    images: bool,
    worker: LocalClipboard,
    state: SyncState,
    pending_poll: Option<Pending<Option<LocalChange>>>,
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.worker.end_session(self.session);
    }
}

impl ClipboardSync {
    pub fn start() -> io::Result<Self> {
        let mut sync = Self::standby(false, false, None)?;
        sync.begin_session()?;
        Ok(sync)
    }

    /// Keep the worker (and X11 selection ownership) alive between connections.
    pub(crate) fn standby(
        long_text: bool,
        images: bool,
        files: Option<PathBuf>,
    ) -> io::Result<Self> {
        let folder = files.map(Folder::new).transpose()?;
        let sequence = (crate::random::<1>()?[0] % 127) + 1;
        let limit = if long_text { MAX_TEXT } else { MAX_INLINE_TEXT };
        Ok(Self {
            session: 0,
            images,
            worker: LocalClipboard::start(limit, images, folder.clone())?,
            folder,
            state: SyncState {
                limit,
                ..SyncState::new(sequence)
            },
            pending_poll: None,
        })
    }

    /// Create an independent per-peer session sharing the same OS clipboard worker.
    pub(crate) fn fork(&self) -> Self {
        let session = self.worker.next_session();
        let sequence = (((u64::from(self.state.sequence) + session) % 127) + 1) as u8;
        Self {
            session,
            folder: self.folder.clone(),
            images: self.images,
            worker: self.worker.clone(),
            state: SyncState {
                limit: self.state.limit,
                ..SyncState::new(sequence)
            },
            pending_poll: None,
        }
    }

    #[cfg(test)]
    pub(super) fn from_worker_for_test(worker: LocalClipboard) -> Self {
        Self {
            session: 0,
            images: false,
            folder: None,
            worker,
            state: SyncState {
                limit: MAX_TEXT,
                ..SyncState::new(1)
            },
            pending_poll: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn simulated(text: std::sync::Arc<std::sync::Mutex<String>>) -> Self {
        Self::simulated_with_busy(text, Default::default())
    }

    #[cfg(test)]
    pub(crate) fn simulated_with_busy(
        text: std::sync::Arc<std::sync::Mutex<String>>,
        busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self::simulated_with_limit(text, busy, MAX_TEXT)
    }

    #[cfg(test)]
    pub(crate) fn simulated_short(text: Arc<std::sync::Mutex<String>>) -> Self {
        Self::simulated_with_limit(text, Default::default(), MAX_INLINE_TEXT)
    }

    #[cfg(test)]
    fn simulated_with_limit(
        text: Arc<std::sync::Mutex<String>>,
        busy: Arc<std::sync::atomic::AtomicBool>,
        limit: usize,
    ) -> Self {
        struct Memory(
            std::sync::Arc<std::sync::Mutex<String>>,
            std::sync::Arc<std::sync::atomic::AtomicBool>,
        );
        impl Backend for Memory {
            fn get_text(&mut self) -> Result<String, ClipboardError> {
                if self.1.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(ClipboardError::Unavailable);
                }
                Ok(self.0.lock().unwrap().clone())
            }
            fn replace(
                &mut self,
                text: &str,
                stamp: Option<Stamp>,
            ) -> Result<Write, ClipboardError> {
                if self.1.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(ClipboardError::Unavailable);
                }
                let mut current = self.0.lock().unwrap();
                replace_checked(Ok(current.clone()), None, stamp, text, |value| {
                    *current = value.to_owned();
                    Ok(())
                })
            }
        }
        let mut sync = Self {
            session: 0,
            images: false,
            folder: None,
            worker: LocalClipboard::with_backend(limit, false, None, move || {
                Some(Memory(text.clone(), busy.clone()))
            })
            .unwrap(),
            state: SyncState {
                limit,
                ..SyncState::new(1)
            },
            pending_poll: None,
        };
        sync.begin_session().unwrap();
        sync
    }

    #[cfg(test)]
    pub(crate) fn simulated_images(data: Arc<std::sync::Mutex<Vec<u8>>>, enabled: bool) -> Self {
        struct Images(Arc<std::sync::Mutex<Vec<u8>>>, bool);
        impl Backend for Images {
            fn get_text(&mut self) -> Result<String, ClipboardError> {
                Err(ClipboardError::ContentNotAvailable)
            }
            fn replace(&mut self, _: &str, _: Option<Stamp>) -> Result<Write, ClipboardError> {
                unreachable!()
            }
            fn get_image(&mut self) -> Result<Picture, ClipboardError> {
                assert!(self.1, "image read while disabled");
                Picture::decode(&self.0.lock().unwrap()).ok_or(ClipboardError::ContentNotAvailable)
            }
            fn replace_image(
                &mut self,
                image: &Picture,
                stamp: Stamp,
            ) -> Result<Write, ClipboardError> {
                assert!(self.1, "image write while disabled");
                if self.stamp(true, false)? != stamp {
                    return Ok(Write::Stale);
                }
                *self.0.lock().unwrap() = image.png().unwrap().to_vec();
                Ok(Write::Written)
            }
        }
        let mut sync = Self {
            session: 0,
            images: enabled,
            folder: None,
            worker: LocalClipboard::with_backend(MAX_INLINE_TEXT, enabled, None, move || {
                Some(Images(data.clone(), enabled))
            })
            .unwrap(),
            state: SyncState::new(1),
            pending_poll: None,
        };
        sync.begin_session().unwrap();
        sync
    }

    #[cfg(test)]
    pub(crate) fn simulated_files(root: &Path, current: Arc<std::sync::Mutex<PathBuf>>) -> Self {
        struct Files(Arc<std::sync::Mutex<PathBuf>>);
        impl Backend for Files {
            fn get_file(&mut self) -> Result<PathBuf, ClipboardError> {
                let path = self.0.lock().unwrap().clone();
                if path.as_os_str().is_empty() {
                    Err(ClipboardError::ContentNotAvailable)
                } else {
                    Ok(path)
                }
            }
            fn get_text(&mut self) -> Result<String, ClipboardError> {
                if self.0.lock().unwrap().as_os_str().is_empty() {
                    return Err(ClipboardError::ContentNotAvailable);
                }
                panic!("file selection must take precedence over text")
            }
            fn replace(&mut self, _: &str, _: Option<Stamp>) -> Result<Write, ClipboardError> {
                unreachable!()
            }
            fn replace_file(&mut self, path: &Path, stamp: Stamp) -> Result<Write, ClipboardError> {
                let mut guard = self.0.lock().unwrap();
                let current = if guard.as_os_str().is_empty() {
                    Stamp::Empty
                } else {
                    Stamp::File(files::path_hash(&guard))
                };
                if current != stamp {
                    return Ok(Write::Stale);
                }
                assert!(path.is_file());
                *guard = path.to_owned();
                Ok(Write::Written)
            }
        }
        let folder = Folder::new(root.to_owned()).unwrap();
        let mut sync = Self {
            session: 0,
            images: false,
            folder: Some(folder.clone()),
            worker: LocalClipboard::with_backend(MAX_INLINE_TEXT, false, Some(folder), move || {
                Some(Files(current.clone()))
            })
            .unwrap(),
            state: SyncState::new(1),
            pending_poll: None,
        };
        sync.begin_session().unwrap();
        sync
    }
    pub(crate) fn files(&self) -> bool {
        self.folder.is_some()
    }

    pub(crate) fn start_preflight_file(&self) -> io::Result<Pending<()>> {
        let Some(folder) = self.folder.clone() else {
            return Ok(Pending::ready(Ok(())));
        };
        spawn_task("mira-file-preflight", move || folder.preflight())
    }

    pub(crate) fn start_read_content(
        &self,
        digest: [u8; 32],
        expected_name: Option<String>,
    ) -> io::Result<Pending<Option<Zeroizing<Vec<u8>>>>> {
        let worker = self.worker.clone();
        if expected_name.is_none() {
            return spawn_task("mira-image-encode", move || {
                pause_if_busy((|| {
                    Ok(worker
                        .request(|reply| Request::ReadImage(digest, reply))?
                        .and_then(|picture| picture.png()))
                })())
            });
        }
        let Some(folder) = self.folder.clone() else {
            return Ok(Pending::ready(Ok(None)));
        };
        let expected = expected_name.expect("checked above");
        spawn_task("mira-file-read", move || {
            pause_if_busy((|| {
                let current = worker.request(Request::CurrentFile)?;
                let Some(path) = current else {
                    return Ok(None);
                };
                if !folder.contains(&path)
                    || path.file_name().and_then(|name| name.to_str()) != Some(expected.as_str())
                {
                    return Ok(None);
                }
                let data = match folder.try_read(&path) {
                    Ok(Some(data)) => data,
                    Ok(None) => return Ok(None),
                    Err(error) if files::retryable(&error) => {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    Err(error) => return Err(error),
                };
                if data.name != expected || data.digest() != digest {
                    return Ok(None);
                }
                // Recheck the selection after reading; do not return bytes that were
                // superseded before the background read completed.
                if worker.request(Request::CurrentFile)?.as_deref() != Some(path.as_path()) {
                    return Ok(None);
                }
                Ok(Some(data.bytes))
            })())
        })
    }

    pub(crate) fn start_stage_file(
        &self,
        data: FileData,
    ) -> io::Result<Pending<Option<PendingFile>>> {
        let Some(folder) = self.folder.clone() else {
            return Ok(Pending::ready(Ok(None)));
        };
        let hash = data.digest();
        if !self.state.accepts_remote(&hash) {
            return Ok(Pending::ready(Ok(None)));
        }
        spawn_task("mira-file-stage", move || folder.stage(&data).map(Some))
    }

    pub(crate) fn accepts_staged_file(&self, file: &PendingFile) -> bool {
        self.files() && self.state.accepts_remote(&file.hash)
    }

    pub(crate) fn start_receive_file(
        &self,
        file: PendingFile,
        stamp: Stamp,
    ) -> io::Result<Pending<(PendingFile, io::Result<bool>)>> {
        let session = self.session;
        let worker = self.worker.clone();
        let enabled = self.files();
        spawn_task("mira-file-write", move || {
            let mut file = file;
            let result = pause_if_busy(if !enabled {
                Err(io::Error::other("文件剪贴板未启用"))
            } else {
                file.verify().and_then(|()| {
                    worker.request(|reply| {
                        Request::WriteFile(session, file.path().to_owned(), stamp, reply)
                    })
                })
            });
            if matches!(result, Ok(true)) {
                // Keep a file once the clipboard references it, even if the
                // awaiting transfer is canceled before receiving this result.
                file.keep();
            }
            Ok((file, result))
        })
    }

    pub(crate) fn finish_receive_file(&mut self, file: &mut PendingFile, written: bool) {
        if written {
            file.keep();
            self.state.last_hash = Some((file.hash, Instant::now()));
            self.state.last_file = Some((file.hash, file.path().to_owned()));
        }
    }

    #[cfg(test)]
    pub(crate) fn read_file(&self, hash: [u8; 32]) -> io::Result<Option<FileData>> {
        self.worker.request(|reply| Request::ReadFile(hash, reply))
    }

    #[cfg(test)]
    pub(crate) fn stage_file(&self, data: FileData) -> io::Result<Option<PendingFile>> {
        let Some(folder) = &self.folder else {
            return Ok(None);
        };
        let hash = data.digest();
        if !self.state.accepts_remote(&hash) {
            return Ok(None);
        }
        Ok(Some(folder.stage(&data)?))
    }

    #[cfg(test)]
    pub(crate) fn receive_file(
        &mut self,
        file: &mut PendingFile,
        stamp: Stamp,
    ) -> io::Result<bool> {
        if !self.files() {
            return Ok(false);
        }
        file.verify()?;
        let session = self.session;
        let written = self
            .worker
            .request(|reply| Request::WriteFile(session, file.path().to_owned(), stamp, reply))?;
        self.finish_receive_file(file, written);
        Ok(written)
    }

    pub(crate) fn images(&self) -> bool {
        self.images
    }

    #[cfg(test)]
    pub(crate) fn read_image(&self, hash: [u8; 32]) -> io::Result<Option<Picture>> {
        self.worker.request(|reply| Request::ReadImage(hash, reply))
    }

    pub(crate) fn start_decode_image(
        &self,
        data: Zeroizing<Vec<u8>>,
    ) -> io::Result<Pending<Arc<Picture>>> {
        spawn_task("mira-image-decode", move || {
            Picture::decode(&data)
                .map(Arc::new)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid PNG"))
        })
    }

    pub(crate) fn start_receive_image(
        &self,
        image: Arc<Picture>,
        stamp: Stamp,
    ) -> io::Result<Pending<bool>> {
        if !self.images {
            return Ok(Pending::ready(Ok(false)));
        }
        if !self.state.accepts_remote(&image.digest()) {
            return Ok(Pending::ready(Ok(false)));
        }
        let session = self.session;
        let worker = self.worker.clone();
        spawn_task("mira-image-write", move || {
            pause_if_busy(worker.request(|reply| Request::WriteImage(session, image, stamp, reply)))
        })
    }

    pub(crate) fn finish_receive_image(&mut self, hash: [u8; 32], written: bool) {
        if written {
            self.state.last_hash = Some((hash, Instant::now()));
            self.state.last_file = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn receive_image(&mut self, image: &Arc<Picture>, stamp: Stamp) -> io::Result<bool> {
        if !self.images {
            return Ok(false);
        }
        let hash = image.digest();
        if !self.state.accepts_remote(&hash) {
            return Ok(false);
        }
        let session = self.session;
        let written = self
            .worker
            .request(|reply| Request::WriteImage(session, image.clone(), stamp, reply))?;
        self.finish_receive_image(hash, written);
        Ok(written)
    }

    pub(crate) fn text_limit(&self) -> usize {
        self.state.limit
    }

    pub(crate) fn long_text(&self) -> bool {
        self.state.limit > MAX_INLINE_TEXT
    }

    pub(crate) fn snapshot(&self) -> io::Result<Stamp> {
        self.worker.request(Request::Snapshot)
    }

    pub(crate) fn read_offer(&self, digest: [u8; 32]) -> io::Result<Option<String>> {
        self.worker
            .request(|reply| Request::ReadOffer(digest, reply))
    }

    #[cfg(test)]
    pub(crate) fn has_sent_marker(&self, digest: &[u8; 32]) -> bool {
        self.state.was_sent_recently(digest)
    }

    pub(crate) fn begin_session(&mut self) -> io::Result<()> {
        // Drop any pending poll from the old session before ordering the reset.
        self.pending_poll = None;
        let session = self.session;
        self.worker
            .request(|reply| Request::BeginSession(session, reply))?;
        self.state.last_hash = None;
        self.state.last_file = None;
        self.state.sent.clear();
        Ok(())
    }

    pub(crate) fn sent(&mut self, digest: [u8; 32]) {
        self.state.remember_sent(digest);
    }

    fn apply_change(&mut self, change: Option<LocalChange>) -> Option<Outgoing> {
        match change {
            None => None,
            Some(change @ (LocalChange::Unsupported | LocalChange::Cleared)) => {
                self.state.last_hash = None;
                self.state.last_file = None;
                Some(if change == LocalChange::Cleared {
                    Outgoing::Cleared
                } else {
                    Outgoing::Unsupported
                })
            }
            Some(LocalChange::Unavailable) => Some(Outgoing::Unavailable),
            Some(LocalChange::File(name, digest)) => {
                self.state.last_hash = None;
                self.state.last_file = None;
                Some(Outgoing::File {
                    name,
                    digest,
                    sequence: self.state.next_sequence(),
                })
            }
            Some(LocalChange::Image(digest)) => {
                // A clipboard manager can republish the pixels we just wrote
                // under a fresh OS revision. Don't announce them back to the phone.
                if self.state.recent(&digest) && !self.state.was_sent_recently(&digest) {
                    return None;
                }
                self.state.last_hash = None;
                self.state.last_file = None;
                Some(Outgoing::Image {
                    digest,
                    sequence: self.state.next_sequence(),
                })
            }
            Some(LocalChange::Text(text)) => self.state.outgoing(text),
        }
    }

    /// Submit or advance the nonblocking clipboard poll used by the daemon.
    /// Outer None means the worker has not returned yet.
    pub(crate) fn poll_for_send_async(&mut self) -> io::Result<Option<Option<Outgoing>>> {
        if self.pending_poll.is_none() {
            let session = self.session;
            self.pending_poll = Some(self.worker.submit(|reply| Request::Poll(session, reply))?);
        }
        let mut pending = self.pending_poll.take().expect("submitted above");
        match pending.poll() {
            None => {
                self.pending_poll = Some(pending);
                Ok(None)
            }
            Some(Ok(change)) => Ok(Some(self.apply_change(change))),
            Some(Err(error)) => Err(error),
        }
    }

    pub(crate) fn poll_in_flight(&self) -> bool {
        self.pending_poll.is_some()
    }

    pub fn poll_for_send(&mut self) -> io::Result<Option<Outgoing>> {
        let session = self.session;
        let change = self.worker.request(|reply| Request::Poll(session, reply))?;
        Ok(self.apply_change(change))
    }

    /// Returns true only when this new remote text was written to the clipboard.
    pub fn receive_remote(&mut self, text: &str) -> io::Result<bool> {
        self.receive_if_current(text, None)
    }

    pub(crate) fn receive_if_current(
        &mut self,
        text: &str,
        stamp: Option<Stamp>,
    ) -> io::Result<bool> {
        if text.is_empty() || !self.state.accepts_remote(&hash_text(text)) {
            return Ok(false);
        }
        if text.len() > self.text_limit() || !valid_text(text) {
            return Err(io::Error::other("剪贴板文本含空字符或超过当前长度限制"));
        }
        let session = self.session;
        let written = self
            .worker
            .request(|reply| Request::Write(session, text.to_owned(), stamp, reply))?;
        if written || stamp.is_none() {
            self.state.remember(text);
        }
        Ok(written)
    }
}

#[test]
fn republished_remote_pixels_do_not_echo_or_suppress_a_new_offer() {
    let mut sync = ClipboardSync::simulated_images(Arc::default(), true);
    let image = |n| Some(LocalChange::Image([n; 32]));
    sync.finish_receive_image([4; 32], true);
    assert!(sync.apply_change(image(4)).is_none());
    assert!(matches!(
        sync.apply_change(image(5)),
        Some(Outgoing::Image { .. })
    ));
    assert!(matches!(
        sync.apply_change(image(4)),
        Some(Outgoing::Image { .. })
    ));
    sync.sent([4; 32]);
    assert!(matches!(
        sync.apply_change(image(4)),
        Some(Outgoing::Image { .. })
    ));
}
