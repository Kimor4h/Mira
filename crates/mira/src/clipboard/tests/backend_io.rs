use super::*;

#[test]
fn open_delay_blocks_repeated_attempts_and_failed_writes() {
    let attempts = Rc::new(Cell::new(0));
    let counter = attempts.clone();
    let mut worker = Worker::new(move || {
        counter.set(counter.get() + 1);
        None::<FakeClipboard>
    });
    assert_eq!(attempts.get(), 0);
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(worker.poll(), None);
    let error = worker.write_if_current("pending", None).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(attempts.get(), 1);
    worker.begin_session();
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(attempts.get(), 1);
}

#[test]
fn retry_uses_one_cached_handle_across_sessions_and_backend_errors() {
    let state = Rc::new(RefCell::new(FakeState::default()));
    let backend = FakeClipboard(state.clone());
    let attempts = Rc::new(Cell::new(0));
    let counter = attempts.clone();
    let mut worker = Worker::with_retry(
        move || {
            let number = counter.get() + 1;
            counter.set(number);
            (number == 2).then(|| backend.clone())
        },
        Duration::ZERO,
    );
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(worker.poll(), None);
    assert!(worker.write_if_current("cached", None).unwrap());
    state.borrow_mut().unavailable = true;
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(worker.poll(), None);
    state.borrow_mut().unavailable = false;
    worker.begin_session();
    assert_eq!(worker.poll(), None);
    assert_eq!(state.borrow().text.as_deref(), Some("cached"));
    assert_eq!(attempts.get(), 2);
}

#[test]
fn worker_polls_local_changes_from_injected_backend() {
    let shared = Rc::new(RefCell::new(FakeState {
        text: Some("before".into()),
        ..FakeState::default()
    }));
    let mut worker = fake_worker(&shared);
    worker.begin_session();
    assert_eq!(worker.poll(), None);
    shared.borrow_mut().text = Some("after".into());
    assert_eq!(worker.poll(), Some(LocalChange::Text("after".into())));
    assert_eq!(worker.poll(), None);
    shared.borrow_mut().text = Some("x".repeat(MAX_INLINE_TEXT + 1));
    assert_eq!(worker.poll(), Some(LocalChange::Unsupported));
    assert_eq!(worker.poll(), None);
}

#[test]
fn worker_write_remote_reports_changes_and_failures() {
    let shared = Rc::new(RefCell::new(FakeState {
        text: Some("before".into()),
        ..FakeState::default()
    }));
    let mut worker = fake_worker(&shared);
    worker.begin_session();
    assert!(worker.write_if_current("from phone", None).unwrap());
    assert_eq!(shared.borrow().text.as_deref(), Some("from phone"));
    assert_eq!(worker.poll(), None);
    assert!(!worker.write_if_current("from phone", None).unwrap());
    shared.borrow_mut().fail_write = true;
    let error = worker.write_if_current("blocked", None).unwrap_err();
    assert!(error.to_string().contains("写入"));
    assert_eq!(worker.poll(), None);
}

#[test]
fn busy_clipboard_preserves_source_and_recovers() {
    let shared = Rc::new(RefCell::new(FakeState {
        fail_write: true,
        ..Default::default()
    }));
    let mut worker = fake_worker(&shared);
    let err = worker
        .write_if_current("synthetic-private", None)
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(err.to_string(), "写入系统剪贴板暂不可用");
    assert!(!format!("{err:?}").contains("synthetic-private"));
    assert_eq!(
        std::error::Error::source(&err)
            .unwrap()
            .downcast_ref::<ClipboardError>(),
        Some(&ClipboardError::Unavailable)
    );
    shared.borrow_mut().fail_write = false;
    assert!(worker.write_if_current("recovered", None).unwrap());
}

#[test]
fn worker_reports_unavailable_once_and_recovers() {
    let shared = Rc::new(RefCell::new(FakeState::default()));
    let mut worker = fake_worker(&shared);
    worker.begin_session();
    assert_eq!(worker.poll(), None);
    shared.borrow_mut().unavailable = true;
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(worker.poll(), None);
    shared.borrow_mut().unavailable = false;
    shared.borrow_mut().text = Some("fresh".into());
    assert_eq!(worker.poll(), Some(LocalChange::Text("fresh".into())));

    let shared = Rc::new(RefCell::new(FakeState {
        text: Some("ready".into()),
        ..FakeState::default()
    }));
    let openable = Rc::new(Cell::new(false));
    let flag = openable.clone();
    let handle = shared.clone();
    let mut worker = Worker::with_retry(
        move || flag.get().then(|| FakeClipboard(handle.clone())),
        Duration::ZERO,
    );
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(worker.poll(), None);
    openable.set(true);
    assert_eq!(worker.poll(), None);
    shared.borrow_mut().text = Some("new".into());
    assert_eq!(worker.poll(), Some(LocalChange::Text("new".into())));
}

#[cfg(windows)]
#[test]
fn acknowledging_windows_file_write_does_not_echo_it_back() {
    use std::path::PathBuf;

    struct FileClipboard(Arc<std::sync::Mutex<(u32, PathBuf)>>);
    impl Backend for FileClipboard {
        fn revision(&self) -> Option<NonZeroU32> {
            NonZeroU32::new(self.0.lock().unwrap().0)
        }
        fn get_file(&mut self) -> Result<PathBuf, ClipboardError> {
            Ok(self.0.lock().unwrap().1.clone())
        }
        fn get_text(&mut self) -> Result<String, ClipboardError> {
            Err(ClipboardError::ContentNotAvailable)
        }
        fn replace(&mut self, _: &str, _: Option<Stamp>) -> Result<Write, ClipboardError> {
            unreachable!()
        }
        fn replace_file(&mut self, path: &Path, stamp: Stamp) -> Result<Write, ClipboardError> {
            if stamp != Stamp::Revision(NonZeroU32::new(1).unwrap()) {
                return Ok(Write::Stale);
            }
            let mut guard = self.0.lock().unwrap();
            guard.0 = 2;
            guard.1 = path.to_owned();
            Ok(Write::Updated(NonZeroU32::new(2).unwrap()))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.txt");
    let new = dir.path().join("new.txt");
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&new, b"new").unwrap();
    let shared = Arc::new(std::sync::Mutex::new((1, old)));
    let state = shared.clone();
    let mut worker = Worker::new(move || Some(FileClipboard(state.clone())));
    worker.folder = Some(Folder::new(dir.path().to_owned()).unwrap());
    worker.begin_session();
    assert!(
        worker
            .write_file(&new, Stamp::Revision(NonZeroU32::new(1).unwrap()))
            .unwrap()
    );
    assert_eq!(
        worker.poll(),
        None,
        "writing a received file echoed it back"
    );
}

#[cfg(windows)]
#[test]
fn acknowledging_windows_text_write_advances_revision_without_echo() {
    struct TextRevisionClipboard {
        revision: u32,
        text: String,
        reads: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Backend for TextRevisionClipboard {
        fn revision(&self) -> Option<NonZeroU32> {
            NonZeroU32::new(self.revision)
        }
        fn get_text(&mut self) -> Result<String, ClipboardError> {
            self.reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(self.text.clone())
        }
        fn replace(&mut self, text: &str, stamp: Option<Stamp>) -> Result<Write, ClipboardError> {
            let result =
                replace_checked(Ok(self.text.clone()), self.revision(), stamp, text, |v| {
                    self.text = v.to_owned();
                    self.revision += 1;
                    Ok(())
                })?;
            Ok(match result {
                Write::Written => Write::Updated(NonZeroU32::new(self.revision).unwrap()),
                other => other,
            })
        }
    }

    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reads_clone = reads.clone();
    let mut worker = Worker::new(move || {
        Some(TextRevisionClipboard {
            revision: 1,
            text: "initial".into(),
            reads: reads_clone.clone(),
        })
    });
    worker.limit = MAX_TEXT;
    worker.begin_session();
    let long_text = "x".repeat(MAX_INLINE_TEXT + 64);
    assert!(
        worker
            .write_if_current(
                &long_text,
                Some(Stamp::Revision(NonZeroU32::new(1).unwrap()))
            )
            .unwrap()
    );
    assert_eq!(
        worker.poll(),
        None,
        "writing received long text must advance revision and avoid echoing"
    );
    assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 0);
}
