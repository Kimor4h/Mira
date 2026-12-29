//! Serialize OS access and return results to the session without blocking its poll loop.
#[cfg(test)]
use super::files::FileData;
#[cfg(windows)]
use super::windows::SystemClipboard;
use super::{
    Picture, Stamp,
    backend::{Backend, ClipboardError, Write},
    files::{self, Folder},
    hash_text,
};
use crate::clipboard_data::{MAX_INLINE_TEXT, valid_text};
#[cfg(not(windows))]
use arboard::Clipboard as SystemClipboard;
use std::{
    collections::BTreeMap,
    io,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq)]
pub(super) enum LocalChange {
    Cleared,
    File(String, [u8; 32]),
    Image([u8; 32]),
    Text(String),
    Unsupported,
    Unavailable,
}

pub(super) enum Request {
    #[cfg(test)]
    ReadFile([u8; 32], SyncSender<io::Result<Option<FileData>>>),
    CurrentFile(SyncSender<io::Result<Option<PathBuf>>>),
    WriteFile(u64, PathBuf, Stamp, SyncSender<io::Result<bool>>),
    BeginSession(u64, SyncSender<io::Result<()>>),
    EndSession(u64),
    Poll(u64, SyncSender<io::Result<Option<LocalChange>>>),
    Snapshot(SyncSender<io::Result<Stamp>>),
    ReadImage([u8; 32], SyncSender<io::Result<Option<Picture>>>),
    WriteImage(u64, Arc<Picture>, Stamp, SyncSender<io::Result<bool>>),
    ReadOffer([u8; 32], SyncSender<io::Result<Option<String>>>),
    Write(u64, String, Option<Stamp>, SyncSender<io::Result<bool>>),
}

enum Access<B> {
    Unopened,
    Waiting(Instant),
    Ready(B),
}

#[derive(Default)]
struct SessionState {
    initialized: bool,
    reported_error: Option<ClipboardError>,
    revision: Option<NonZeroU32>,
    baseline: Option<[u8; 32]>,
    retry_file: Option<([u8; 32], u8, u8)>,
}

impl SessionState {
    fn report_once(&mut self, error: ClipboardError) -> Option<LocalChange> {
        if self.reported_error.as_ref() == Some(&error) {
            return None;
        }
        let event = match error {
            ClipboardError::Unavailable => Some(LocalChange::Unavailable),
            ClipboardError::Unsupported => Some(LocalChange::Unsupported),
            ClipboardError::ContentNotAvailable => None,
        };
        self.reported_error = Some(error);
        event
    }
}

pub(super) struct Worker<B: Backend> {
    access: Access<B>,
    open: Box<dyn FnMut() -> Option<B>>,
    retry_delay: Duration,
    sessions: BTreeMap<u64, SessionState>,
    pub(super) folder: Option<Folder>,
    pub(super) images: bool,
    pub(super) limit: usize,
}

impl<B: Backend> Worker<B> {
    pub(super) fn new(open: impl FnMut() -> Option<B> + 'static) -> Self {
        Self::with_retry(open, Duration::from_secs(5))
    }

    pub(super) fn with_retry(
        open: impl FnMut() -> Option<B> + 'static,
        retry_delay: Duration,
    ) -> Self {
        Self {
            access: Access::Unopened,
            open: Box::new(open),
            retry_delay,
            sessions: BTreeMap::new(),
            folder: None,
            images: false,
            limit: MAX_INLINE_TEXT,
        }
    }

    fn clipboard(&mut self) -> Option<&mut B> {
        let due = match self.access {
            Access::Ready(_) => false,
            Access::Waiting(deadline) => Instant::now() >= deadline,
            Access::Unopened => true,
        };
        if due {
            self.access = (self.open)().map_or_else(
                || Access::Waiting(Instant::now() + self.retry_delay),
                Access::Ready,
            );
        }
        match &mut self.access {
            Access::Ready(handle) => Some(handle),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn begin_session(&mut self) {
        self.begin_session_for(0);
    }

    pub(super) fn begin_session_for(&mut self, session: u64) {
        // Never replay text copied before authentication or while disconnected.
        let state = self.sessions.entry(session).or_default();
        state.baseline = None;
        state.retry_file = None;
        state.reported_error = None;
        let initialized = self.initialize_for(session);
        self.sessions.entry(session).or_default().initialized = initialized;
    }

    pub(super) fn end_session(&mut self, session: u64) {
        self.sessions.remove(&session);
    }

    fn initialize_for(&mut self, session: u64) -> bool {
        let files = self.folder.is_some();
        let images = self.images;
        let Some(clipboard) = self.clipboard() else {
            return false;
        };
        let stamp = clipboard.stamp(images, files);
        let state = self.sessions.entry(session).or_default();
        state.baseline = match stamp {
            Ok(Stamp::Digest(hash) | Stamp::Image(hash) | Stamp::File(hash)) => Some(hash),
            Ok(Stamp::Revision(rev)) => {
                state.revision = Some(rev);
                return true;
            }
            Ok(Stamp::Empty) => None,
            Err(ClipboardError::Unavailable) => return false,
            _ => None,
        };
        state.revision = None;
        true
    }

    #[cfg(test)]
    pub(super) fn poll(&mut self) -> Option<LocalChange> {
        self.poll_for(0)
    }

    pub(super) fn poll_for(&mut self, session: u64) -> Option<LocalChange> {
        if !self.sessions.get(&session).is_some_and(|s| s.initialized) {
            let initialized = self.initialize_for(session);
            let state = self.sessions.entry(session).or_default();
            state.initialized = initialized;
            if !initialized {
                return state.report_once(ClipboardError::Unavailable);
            }
            state.reported_error = None;
            return None;
        }
        let images = self.images;
        let previous = self.sessions.get(&session).and_then(|s| s.revision);
        let files = self.folder.is_some();
        let Some(clipboard) = self.clipboard() else {
            return self
                .sessions
                .entry(session)
                .or_default()
                .report_once(ClipboardError::Unavailable);
        };
        // Sample before reading. A concurrent copy must trigger another poll.
        let revision = clipboard.revision();
        if previous.is_some() {
            if revision.is_none() {
                // The initial snapshot may be just a counter, without a hash.
                // Losing access to the counter is not evidence of a new copy.
                return self
                    .sessions
                    .entry(session)
                    .or_default()
                    .report_once(ClipboardError::Unavailable);
            }
            if revision == previous {
                self.sessions.entry(session).or_default().reported_error = None;
                return None;
            }
        }
        let revision_changed = previous.is_some() && revision.is_some();
        if files {
            match clipboard.get_file() {
                Ok(path) => {
                    let hash = files::path_hash(&path);
                    let folder = self.folder.as_ref().expect("files enabled");
                    let state = self.sessions.entry(session).or_default();
                    // Without an OS counter, the same selection is not a new
                    // clipboard change. With one, a real re-copy of a file is.
                    if revision.is_none() && state.baseline == Some(hash) {
                        state.reported_error = None;
                        return None;
                    }
                    let retry_file = state.retry_file.take();
                    let (_, attempt, skip) = retry_file
                        .filter(|(path_hash, _, _)| *path_hash == hash)
                        .unwrap_or((hash, 0, 0));
                    if skip > 0 {
                        state.retry_file = Some((hash, attempt, skip - 1));
                        return None;
                    }
                    match folder.try_read(&path) {
                        Ok(Some(data)) => {
                            let change = LocalChange::File(data.name.clone(), data.digest());
                            state.baseline = Some(hash);
                            state.revision = revision;
                            state.reported_error = None;
                            return Some(change);
                        }
                        Err(e) if files::retryable(&e) && attempt < 5 => {
                            // Retry a busy or still-changing source, but cancel
                            // any older transfer as soon as the selection moves.
                            state.retry_file = Some((hash, attempt + 1, (1 << attempt) - 1));
                            return (attempt == 0).then_some(LocalChange::Cleared);
                        }
                        _ => {
                            state.baseline = Some(hash);
                            state.revision = revision;
                            state.reported_error = None;
                            return Some(LocalChange::Unsupported);
                        }
                    }
                }
                Err(ClipboardError::ContentNotAvailable) => (),
                Err(ClipboardError::Unavailable) => {
                    return self
                        .sessions
                        .entry(session)
                        .or_default()
                        .report_once(ClipboardError::Unavailable);
                }
                Err(error) => {
                    let state = self.sessions.entry(session).or_default();
                    state.revision = revision;
                    state.baseline = None;
                    return state.report_once(error);
                }
            }
        }
        let snapshot = clipboard.get_text();
        if images && matches!(snapshot, Err(ClipboardError::ContentNotAvailable)) {
            match clipboard.get_image() {
                Ok(image) => {
                    let hash = image.digest();
                    let state = self.sessions.entry(session).or_default();
                    let old = state.baseline.replace(hash);
                    state.revision = revision;
                    state.reported_error = None;
                    return (revision_changed || old != Some(hash))
                        .then_some(LocalChange::Image(hash));
                }
                Err(ClipboardError::Unavailable) => {
                    return self
                        .sessions
                        .entry(session)
                        .or_default()
                        .report_once(ClipboardError::Unavailable);
                }
                Err(ClipboardError::ContentNotAvailable) => {
                    let state = self.sessions.entry(session).or_default();
                    state.revision = revision;
                    state.reported_error = None;
                    return (revision_changed || state.baseline.take().is_some())
                        .then_some(LocalChange::Cleared);
                }
                Err(error) => {
                    let state = self.sessions.entry(session).or_default();
                    state.revision = revision;
                    state.baseline = None;
                    return state.report_once(error);
                }
            }
        }
        if matches!(snapshot, Err(ClipboardError::Unavailable)) {
            // Keep the old revision so we retry this change after a busy clipboard.
            return self
                .sessions
                .entry(session)
                .or_default()
                .report_once(ClipboardError::Unavailable);
        }
        let limit = self.limit;
        let state = self.sessions.entry(session).or_default();
        state.revision = revision;
        let text = match snapshot {
            Ok(text) => text,
            Err(ClipboardError::ContentNotAvailable) => {
                state.reported_error = None;
                return (revision_changed || state.baseline.take().is_some())
                    .then_some(LocalChange::Cleared);
            }
            Err(error) => {
                state.baseline = None;
                return state.report_once(error);
            }
        };
        state.reported_error = None;
        if text.is_empty() {
            return (revision_changed || state.baseline.take().is_some())
                .then_some(LocalChange::Cleared);
        }
        let hash = hash_text(&text);
        // An explicit re-copy after an expired offer can have identical bytes.
        // Without a counter, wait for a distinct observation (e.g. a clear).
        let recopied_long =
            revision.is_some() && text.len() > MAX_INLINE_TEXT && text.len() <= limit;
        if state.baseline == Some(hash) && !recopied_long {
            return None;
        }
        state.baseline = Some(hash);
        if text.len() > limit || !valid_text(&text) {
            return Some(LocalChange::Unsupported);
        }
        Some(LocalChange::Text(text))
    }

    pub(super) fn snapshot(&mut self) -> io::Result<Stamp> {
        let unavailable =
            |error| crate::diagnostics::Fault::Snapshot.mapped("无法检查剪贴板状态", error);
        let images = self.images;
        let files = self.folder.is_some();
        self.clipboard()
            .ok_or_else(|| unavailable(ClipboardError::Unavailable))?
            .stamp(images, files)
            .map_err(unavailable)
    }

    fn current_file(&mut self) -> Result<PathBuf, ClipboardError> {
        if self.folder.is_none() {
            return Err(ClipboardError::ContentNotAvailable);
        }
        self.clipboard()
            .ok_or(ClipboardError::Unavailable)?
            .get_file()
    }

    fn current_file_io(&mut self) -> io::Result<Option<PathBuf>> {
        match self.current_file() {
            Ok(path) => Ok(Some(path)),
            Err(ClipboardError::Unavailable) => Err(io::ErrorKind::WouldBlock.into()),
            Err(_) => Ok(None),
        }
    }

    #[cfg(test)]
    fn read_file(&mut self, digest: [u8; 32]) -> io::Result<Option<FileData>> {
        if self.folder.is_none() {
            return Ok(None);
        }
        match self
            .clipboard()
            .ok_or(io::ErrorKind::WouldBlock)?
            .get_file()
        {
            Ok(path) => match self.folder.as_ref().expect("files enabled").try_read(&path) {
                Ok(data) => Ok(data.filter(|data| data.digest() == digest)),
                Err(e) if files::retryable(&e) => Err(io::ErrorKind::WouldBlock.into()),
                Err(e) => Err(e),
            },
            Err(ClipboardError::Unavailable) => Err(io::ErrorKind::WouldBlock.into()),
            Err(_) => Ok(None),
        }
    }
    #[cfg(all(test, windows))]
    pub(super) fn write_file(&mut self, path: &Path, stamp: Stamp) -> io::Result<bool> {
        self.write_file_for(0, path, stamp)
    }
    pub(super) fn write_file_for(
        &mut self,
        session: u64,
        path: &Path,
        stamp: Stamp,
    ) -> io::Result<bool> {
        if self.folder.is_none() {
            return Ok(false);
        }
        let backend = self.clipboard().ok_or(io::ErrorKind::WouldBlock)?;
        let result = backend.replace_file(path, stamp);
        #[cfg(windows)]
        let result = match result {
            Ok(Write::Updated(revision)) => {
                self.sessions.entry(session).or_default().revision = Some(revision);
                Ok(Write::Written)
            }
            other => other,
        };
        match result {
            Ok(Write::Written) => {
                let state = self.sessions.entry(session).or_default();
                state.baseline = Some(files::path_hash(path));
                state.initialized = true;
                state.reported_error = None;
                Ok(true)
            }
            Err(ClipboardError::Unavailable) => Err(io::ErrorKind::WouldBlock.into()),
            _ => Ok(false),
        }
    }
    // URI lists may also offer text or pixels identical to an earlier selection.
    // Respect the same precedence as poll() between polls and on delayed writes.
    fn changed_to_file(&mut self) -> io::Result<bool> {
        if self.folder.is_none() {
            return Ok(false);
        }
        let clipboard = self.clipboard().ok_or(io::ErrorKind::WouldBlock)?;
        if clipboard.revision().is_some() {
            return Ok(false);
        } // Windows checks under the clipboard lock.
        match clipboard.get_file() {
            Err(ClipboardError::ContentNotAvailable) => Ok(false),
            Err(ClipboardError::Unavailable) => Err(io::ErrorKind::WouldBlock.into()),
            _ => Ok(true),
        }
    }
    fn read_image(&mut self, digest: [u8; 32]) -> io::Result<Option<Picture>> {
        if !self.images || self.changed_to_file()? {
            return Ok(None);
        }
        let clipboard = self.clipboard().ok_or(io::ErrorKind::WouldBlock)?;
        match clipboard.get_text() {
            Err(ClipboardError::ContentNotAvailable) => {}
            Err(ClipboardError::Unavailable) => return Err(io::ErrorKind::WouldBlock.into()),
            _ => return Ok(None),
        }
        match clipboard.get_image() {
            Ok(image) if image.digest() == digest => Ok(Some(image)),
            Err(ClipboardError::Unavailable) => Err(io::ErrorKind::WouldBlock.into()),
            _ => Ok(None),
        }
    }

    fn write_image_for(&mut self, session: u64, image: &Picture, stamp: Stamp) -> io::Result<bool> {
        if !self.images || (!matches!(stamp, Stamp::File(_)) && self.changed_to_file()?) {
            return Ok(false);
        }
        let result = self
            .clipboard()
            .ok_or(io::ErrorKind::WouldBlock)?
            .replace_image(image, stamp);
        #[cfg(windows)]
        let result = match result {
            Ok(Write::Updated(revision)) => {
                self.sessions.entry(session).or_default().revision = Some(revision);
                Ok(Write::Written)
            }
            other => other,
        };
        match result {
            Ok(Write::Written) => {
                let state = self.sessions.entry(session).or_default();
                state.baseline = Some(image.digest());
                state.initialized = true;
                state.reported_error = None;
                Ok(true)
            }
            Err(ClipboardError::Unavailable) => Err(io::ErrorKind::WouldBlock.into()),
            Err(ClipboardError::Unsupported) => Err(io::Error::other("图片格式不支持")),
            _ => Ok(false),
        }
    }

    fn read_offer(&mut self, digest: [u8; 32]) -> io::Result<Option<String>> {
        if self.changed_to_file()? {
            return Ok(None);
        }
        let text = match self.clipboard().map(Backend::get_text) {
            Some(Ok(text)) => text,
            None | Some(Err(ClipboardError::Unavailable)) => {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            Some(Err(_)) => return Ok(None),
        };
        Ok((text.len() > MAX_INLINE_TEXT
            && text.len() <= self.limit
            && valid_text(&text)
            && hash_text(&text) == digest)
            .then_some(text))
    }

    #[cfg(test)]
    pub(super) fn write_if_current(
        &mut self,
        text: &str,
        stamp: Option<Stamp>,
    ) -> io::Result<bool> {
        self.write_if_current_for(0, text, stamp)
    }

    pub(super) fn write_if_current_for(
        &mut self,
        session: u64,
        text: &str,
        stamp: Option<Stamp>,
    ) -> io::Result<bool> {
        if matches!(
            stamp,
            Some(Stamp::Empty | Stamp::Digest(_) | Stamp::Image(_))
        ) && self.changed_to_file()?
        {
            return Ok(false);
        }
        let unavailable = || {
            crate::diagnostics::Fault::Busy
                .mapped("写入系统剪贴板暂不可用", ClipboardError::Unavailable)
        };
        let clipboard = self.clipboard().ok_or_else(unavailable)?;
        let result = clipboard
            .replace(text, stamp)
            .map_err(|error| match error {
                ClipboardError::Unavailable => unavailable(),
                _ => crate::diagnostics::Fault::WriteFailed.mapped("写入系统剪贴板失败", error),
            })?;
        #[cfg(windows)]
        let result = match result {
            Write::Updated(revision) => {
                self.sessions.entry(session).or_default().revision = Some(revision);
                Write::Written
            }
            other => other,
        };
        if result == Write::Stale {
            return Ok(false);
        }
        let state = self.sessions.entry(session).or_default();
        state.baseline = Some(hash_text(text));
        state.initialized = true;
        state.reported_error = None;
        Ok(result == Write::Written)
    }
}

pub(crate) struct Pending<T> {
    receiver: mpsc::Receiver<io::Result<T>>,
}

impl<T> Pending<T> {
    pub(super) fn ready(value: io::Result<T>) -> Self {
        let (sender, receiver) = mpsc::sync_channel(1);
        let _ = sender.send(value);
        Self { receiver }
    }

    pub(crate) fn poll(&mut self) -> Option<io::Result<T>> {
        match self.receiver.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(io::Error::other("后台任务已停止"))),
        }
    }
}

#[cfg(test)]
pub(crate) fn pending_pair<T>() -> (mpsc::SyncSender<io::Result<T>>, Pending<T>) {
    let (sender, receiver) = mpsc::sync_channel(1);
    (sender, Pending { receiver })
}

pub(super) fn pause_if_busy<T>(result: io::Result<T>) -> io::Result<T> {
    if result
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
    {
        thread::sleep(Duration::from_millis(25));
    }
    result
}

pub(super) fn spawn_task<T: Send + 'static>(
    name: &str,
    run: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<Pending<T>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new().name(name.into()).spawn(move || {
        let _ = sender.send(run());
    })?;
    Ok(Pending { receiver })
}

struct LocalClipboardInner {
    sender: Option<Sender<Request>>,
    worker: Option<JoinHandle<()>>,
    next_session: AtomicU64,
}

impl Drop for LocalClipboardInner {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone)]
pub(super) struct LocalClipboard {
    inner: std::sync::Arc<LocalClipboardInner>,
}

impl LocalClipboard {
    pub(super) fn start(limit: usize, images: bool, folder: Option<Folder>) -> io::Result<Self> {
        #[cfg(windows)]
        let open = move || SystemClipboard::new(limit).ok();
        #[cfg(not(windows))]
        let open = || SystemClipboard::new().ok();
        Self::with_backend(limit, images, folder, open)
    }

    pub(super) fn with_backend<B: Backend + 'static>(
        limit: usize,
        images: bool,
        folder: Option<Folder>,
        open: impl FnMut() -> Option<B> + Send + 'static,
    ) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("mira-clipboard".into())
            .spawn(move || {
                let mut state = Worker::new(open);
                state.limit = limit;
                state.images = images;
                state.folder = folder;
                while let Ok(request) = receiver.recv() {
                    match request {
                        Request::BeginSession(session, reply) => {
                            state.begin_session_for(session);
                            let _ = reply.send(Ok(()));
                        }
                        Request::EndSession(session) => {
                            state.end_session(session);
                        }
                        Request::Poll(session, reply) => {
                            let _ = reply.send(Ok(state.poll_for(session)));
                        }
                        Request::Snapshot(reply) => {
                            let _ = reply.send(state.snapshot());
                        }
                        Request::CurrentFile(reply) => {
                            let _ = reply.send(state.current_file_io());
                        }
                        #[cfg(test)]
                        Request::ReadFile(hash, reply) => {
                            let _ = reply.send(state.read_file(hash));
                        }
                        Request::WriteFile(session, path, stamp, reply) => {
                            let _ = reply.send(state.write_file_for(session, &path, stamp));
                        }
                        Request::ReadImage(hash, reply) => {
                            let _ = reply.send(state.read_image(hash));
                        }
                        Request::WriteImage(session, image, stamp, reply) => {
                            let _ = reply.send(state.write_image_for(session, &image, stamp));
                        }
                        Request::ReadOffer(digest, reply) => {
                            let _ = reply.send(state.read_offer(digest));
                        }
                        Request::Write(session, text, stamp, reply) => {
                            let _ = reply.send(state.write_if_current_for(session, &text, stamp));
                        }
                    }
                }
            })?;
        Ok(Self {
            inner: std::sync::Arc::new(LocalClipboardInner {
                sender: Some(sender),
                worker: Some(worker),
                next_session: AtomicU64::new(1),
            }),
        })
    }

    pub(super) fn next_session(&self) -> u64 {
        self.inner.next_session.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn end_session(&self, session: u64) {
        if let Some(sender) = self.inner.sender.as_ref() {
            let _ = sender.send(Request::EndSession(session));
        }
    }

    pub(super) fn submit<T>(
        &self,
        make: impl FnOnce(SyncSender<io::Result<T>>) -> Request,
    ) -> io::Result<Pending<T>> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let stopped = || io::Error::other("剪贴板线程已停止");
        self.inner
            .sender
            .as_ref()
            .ok_or_else(stopped)?
            .send(make(sender))
            .map_err(|_| stopped())?;
        Ok(Pending { receiver })
    }

    pub(super) fn request<T>(
        &self,
        make: impl FnOnce(SyncSender<io::Result<T>>) -> Request,
    ) -> io::Result<T> {
        let pending = self.submit(make)?;
        let stopped = || io::Error::other("剪贴板线程已停止");
        pending.receiver.recv().map_err(|_| stopped())?
    }
}
