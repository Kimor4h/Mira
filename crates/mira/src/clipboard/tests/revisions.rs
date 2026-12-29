use super::backend::{replace_file_stamped, replace_image_stamped, replace_text_stamped};
use super::*;
use std::path::PathBuf;

#[test]
fn unidentifiable_images_never_authorize_delayed_writes() {
    let shared = Rc::new(RefCell::new(FakeState::default()));
    let mut worker = fake_worker(&shared);
    worker.begin_session();
    let empty = worker.snapshot().unwrap();
    assert_eq!(empty, Stamp::Empty);
    shared.borrow_mut().text = Some("first".into());
    assert!(!worker.write_if_current("late", Some(empty)).unwrap());
    assert_eq!(shared.borrow().text.as_deref(), Some("first"));
    let stamp = worker.snapshot().unwrap();
    shared.borrow_mut().text = None;
    assert!(!worker.write_if_current("late", Some(stamp)).unwrap());
    assert!(shared.borrow().text.is_none());
    shared.borrow_mut().revision = NonZeroU32::new(1);
    let stamp = worker.snapshot().unwrap();
    shared.borrow_mut().revision = NonZeroU32::new(2);
    assert!(!worker.write_if_current("late", Some(stamp)).unwrap());
    assert!(shared.borrow().text.is_none());
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Content {
    Empty,
    Busy,
    UnsupportedText,
    UnsupportedImage,
    UnsupportedFiles,
    Text(String),
    Image(Vec<u8>),
    File(PathBuf),
}

struct LinuxLike(Content);
impl Backend for LinuxLike {
    fn get_file(&mut self) -> Result<PathBuf, ClipboardError> {
        match &self.0 {
            Content::Busy => Err(ClipboardError::Unavailable),
            Content::File(path) => Ok(path.clone()),
            Content::UnsupportedFiles => Err(ClipboardError::Unsupported),
            _ => Err(ClipboardError::ContentNotAvailable),
        }
    }
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        match &self.0 {
            Content::Text(text) => Ok(text.clone()),
            Content::UnsupportedText => Err(ClipboardError::Unsupported),
            _ => Err(ClipboardError::ContentNotAvailable),
        }
    }
    fn get_image(&mut self) -> Result<Picture, ClipboardError> {
        match &self.0 {
            Content::Image(rgba) => Picture::new(1, 1, rgba.clone()),
            Content::UnsupportedImage => Err(ClipboardError::Unsupported),
            _ => Err(ClipboardError::ContentNotAvailable),
        }
    }
    fn replace(&mut self, text: &str, stamp: Option<Stamp>) -> Result<Write, ClipboardError> {
        replace_text_stamped(self, text, stamp, |backend, value| {
            backend.0 = Content::Text(value.to_owned());
            Ok(())
        })
    }
    fn replace_image(&mut self, image: &Picture, stamp: Stamp) -> Result<Write, ClipboardError> {
        replace_image_stamped(self, image, stamp, |backend| {
            backend.0 = Content::Image(image.rgba.to_vec());
            Ok(())
        })
    }
    fn replace_file(&mut self, path: &Path, stamp: Stamp) -> Result<Write, ClipboardError> {
        replace_file_stamped(self, stamp, |backend| {
            backend.0 = Content::File(path.to_owned());
            Ok(())
        })
    }
}

const UNSUPPORTED: [Content; 3] = [
    Content::UnsupportedText,
    Content::UnsupportedImage,
    Content::UnsupportedFiles,
];

fn delayed_writes(content: Content, stamp: Stamp) -> [Write; 3] {
    let pic = Picture::new(1, 1, vec![10, 20, 30, 255]).unwrap();
    let mut text = LinuxLike(content.clone());
    let mut image = LinuxLike(content.clone());
    let mut file = LinuxLike(content.clone());
    let results = [
        text.replace("remote", Some(stamp)).unwrap(),
        image.replace_image(&pic, stamp).unwrap(),
        file.replace_file(Path::new("remote.txt"), stamp).unwrap(),
    ];
    if results.iter().all(|result| *result == Write::Stale) {
        assert_eq!(text.0, content);
        assert_eq!(image.0, content);
        assert_eq!(file.0, content);
    }
    results
}

const ALL_STALE: [Write; 3] = [Write::Stale, Write::Stale, Write::Stale];

#[test]
fn conditional_writes_retry_busy_checks_and_preserve_matching_text() {
    let mut backend = LinuxLike(Content::Text("original".into()));
    let stamp = backend.stamp(true, true).unwrap();
    let image = Picture::new(1, 1, vec![10, 20, 30, 255]).unwrap();
    backend.0 = Content::Busy;
    assert_eq!(
        backend.replace("remote", Some(stamp)),
        Err(ClipboardError::Unavailable)
    );
    assert_eq!(
        backend.replace_image(&image, stamp),
        Err(ClipboardError::Unavailable)
    );
    assert_eq!(
        backend.replace_file(Path::new("remote.txt"), stamp),
        Err(ClipboardError::Unavailable)
    );
    backend.0 = Content::Text("original".into());
    assert_eq!(
        backend.replace("original", Some(stamp)),
        Ok(Write::Unchanged)
    );
    assert_eq!(
        delayed_writes(backend.0, stamp),
        [Write::Written, Write::Written, Write::Written]
    );
}

#[test]
fn empty_snapshot_cannot_overwrite_unsupported_content() {
    let empty = LinuxLike(Content::Empty).stamp(true, true).unwrap();
    let results = UNSUPPORTED.map(|content| delayed_writes(content, empty));
    assert_eq!(
        results, [ALL_STALE; 3],
        "rows and columns: text, image, file"
    );
}

#[test]
fn unsupported_snapshot_never_authorizes_even_the_same_format() {
    for initial in UNSUPPORTED {
        match LinuxLike(initial).stamp(true, true) {
            Err(ClipboardError::Unsupported) => continue,
            Err(error) => panic!("unexpected snapshot error: {error}"),
            Ok(stamp) => {
                let results = UNSUPPORTED.map(|content| delayed_writes(content, stamp));
                assert_eq!(results, [ALL_STALE; 3]);
                assert_eq!(delayed_writes(Content::Empty, stamp), ALL_STALE);
            }
        }
    }
}

#[test]
fn checked_text_write_requires_a_truly_empty_clipboard() {
    let result = replace_checked(
        Err(ClipboardError::Unsupported),
        None,
        Some(Stamp::Empty),
        "late",
        |_| panic!("overwrote unsupported content"),
    );
    assert_eq!(result, Ok(Write::Stale));
}

#[test]
fn worker_rejects_delayed_writes_over_unsupported_content() {
    use super::worker::{LocalClipboard, Request};

    let dir = tempfile::tempdir().unwrap();
    for content in UNSUPPORTED {
        let folder = Folder::new(dir.path().to_owned()).unwrap();
        let clipboard =
            LocalClipboard::with_backend(MAX_INLINE_TEXT, true, Some(folder), move || {
                Some(LinuxLike(content.clone()))
            })
            .unwrap();
        let session = clipboard.next_session();
        clipboard
            .request(|tx| Request::BeginSession(session, tx))
            .unwrap();
        let image = Arc::new(Picture::new(1, 1, vec![10, 20, 30, 255]).unwrap());
        let path = dir.path().join("received.txt");
        assert!(
            !clipboard
                .request(|tx| Request::Write(session, "late".into(), Some(Stamp::Empty), tx))
                .unwrap()
        );
        assert!(
            !clipboard
                .request(|tx| Request::WriteImage(session, image, Stamp::Empty, tx))
                .unwrap()
        );
        assert!(
            !clipboard
                .request(|tx| Request::WriteFile(session, path, Stamp::Empty, tx))
                .unwrap()
        );
    }
}

#[test]
fn empty_and_unmatched_stamps_handle_stale_transitions() {
    let pic = Picture::new(1, 1, vec![10, 20, 30, 255]).unwrap();
    let path = PathBuf::from("example.txt");
    assert_eq!(
        LinuxLike(Content::Empty).stamp(true, true).unwrap(),
        Stamp::Empty
    );

    // Empty -> Empty writes cleanly for text, image, and file.
    let mut backend = LinuxLike(Content::Empty);
    assert_eq!(
        backend.replace("hello", Some(Stamp::Empty)).unwrap(),
        Write::Written
    );
    let mut backend = LinuxLike(Content::Empty);
    assert_eq!(
        backend.replace_image(&pic, Stamp::Empty).unwrap(),
        Write::Written
    );
    let mut backend = LinuxLike(Content::Empty);
    assert_eq!(
        backend.replace_file(&path, Stamp::Empty).unwrap(),
        Write::Written
    );

    // Transitioning from Empty to Text/Image/File is Stale.
    let mut backend = LinuxLike(Content::Text("local".into()));
    assert_eq!(
        backend.replace("remote", Some(Stamp::Empty)).unwrap(),
        Write::Stale
    );
    assert_eq!(
        backend.replace_image(&pic, Stamp::Empty).unwrap(),
        Write::Stale
    );
    assert_eq!(
        backend.replace_file(&path, Stamp::Empty).unwrap(),
        Write::Stale
    );

    // Unidentifiable image (when images=false at snapshot) is never overwritten by delayed text or file.
    let mut backend = LinuxLike(Content::Image(vec![1, 2, 3, 255]));
    let stamp = backend.stamp(false, false).unwrap();
    assert_eq!(stamp, Stamp::Empty);
    assert_eq!(
        backend.replace("remote", Some(stamp)).unwrap(),
        Write::Stale
    );
    assert_eq!(backend.replace_file(&path, stamp).unwrap(), Write::Stale);

    // Transitioning from Text/Image/File to Empty/Unsupported is Stale, never Err.
    let mut backend = LinuxLike(Content::Image(vec![1, 2, 3, 255]));
    let image_stamp = backend.stamp(true, false).unwrap();
    let mut backend = LinuxLike(Content::File(path.clone()));
    let file_stamp = backend.stamp(false, true).unwrap();
    for cleared in [Content::Empty, Content::UnsupportedText] {
        let mut backend = LinuxLike(cleared);
        assert_eq!(
            backend.replace("remote", Some(image_stamp)).unwrap(),
            Write::Stale
        );
        assert_eq!(
            backend.replace("remote", Some(file_stamp)).unwrap(),
            Write::Stale
        );
        assert_eq!(
            backend.replace_image(&pic, image_stamp).unwrap(),
            Write::Stale
        );
        assert_eq!(
            backend.replace_file(&path, file_stamp).unwrap(),
            Write::Stale
        );
    }
}

#[test]
fn new_revision_allows_reoffering_the_same_long_text() {
    let shared = Rc::new(RefCell::new(FakeState {
        revision: NonZeroU32::new(1),
        ..FakeState::default()
    }));
    let mut worker = fake_worker(&shared);
    worker.limit = MAX_TEXT;
    worker.begin_session();
    let text = "a".repeat(MAX_INLINE_TEXT + 1);
    shared.borrow_mut().text = Some(text.clone());
    for revision in 2..=3 {
        shared.borrow_mut().revision = NonZeroU32::new(revision);
        assert_eq!(worker.poll(), Some(LocalChange::Text(text.clone())));
        assert_eq!(worker.poll(), None);
    }
}

#[test]
fn revision_skips_unchanged_content_and_retries_a_busy_clipboard() {
    let shared = Rc::new(RefCell::new(FakeState {
        text: Some("before".into()),
        revision: NonZeroU32::new(u32::MAX),
        ..FakeState::default()
    }));
    let mut worker = fake_worker(&shared);
    worker.begin_session();
    for _ in 0..10 {
        assert_eq!(worker.poll(), None);
    }
    shared.borrow_mut().revision = None;
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(worker.poll(), None);
    shared.borrow_mut().revision = NonZeroU32::new(u32::MAX);
    assert_eq!(worker.poll(), None);
    assert_eq!(shared.borrow().reads, 0);

    shared.borrow_mut().revision = NonZeroU32::new(1);
    shared.borrow_mut().text = Some("after".into());
    shared.borrow_mut().unavailable = true;
    assert_eq!(worker.poll(), Some(LocalChange::Unavailable));
    assert_eq!(worker.poll(), None);
    shared.borrow_mut().unavailable = false;
    assert_eq!(worker.poll(), Some(LocalChange::Text("after".into())));
    assert_eq!(worker.poll(), None);
    assert_eq!(shared.borrow().reads, 3);
}

#[test]
fn reconnect_excludes_offline_copies_with_or_without_a_revision() {
    for counters in [false, true] {
        let shared = Rc::new(RefCell::new(FakeState::default()));
        let mut worker = fake_worker(&shared);
        let copy = |revision, text: &str| {
            let mut state = shared.borrow_mut();
            state.text = Some(text.to_owned());
            state.revision = NonZeroU32::new(if counters { revision } else { 0 });
        };
        copy(1, "before");
        worker.begin_session();
        copy(2, "online");
        assert_eq!(worker.poll(), Some(LocalChange::Text("online".into())));
        copy(3, "while offline");
        worker.begin_session();
        assert_eq!(worker.poll(), None);
        copy(4, "online again");
        assert_eq!(
            worker.poll(),
            Some(LocalChange::Text("online again".into()))
        );
    }
}

#[test]
fn recopied_image_on_new_revision_is_reported_again() {
    struct ImageClipboard(Arc<std::sync::Mutex<u32>>);
    impl Backend for ImageClipboard {
        fn revision(&self) -> Option<NonZeroU32> {
            NonZeroU32::new(*self.0.lock().unwrap())
        }
        fn get_text(&mut self) -> Result<String, ClipboardError> {
            Err(ClipboardError::ContentNotAvailable)
        }
        fn replace(&mut self, _: &str, _: Option<Stamp>) -> Result<Write, ClipboardError> {
            unreachable!()
        }
        fn get_image(&mut self) -> Result<Picture, ClipboardError> {
            Picture::new(1, 1, vec![30, 80, 170, 255])
        }
    }
    let revision = Arc::new(std::sync::Mutex::new(1));
    let backend = revision.clone();
    let mut worker = Worker::new(move || Some(ImageClipboard(backend.clone())));
    worker.images = true;
    worker.begin_session();
    *revision.lock().unwrap() = 2;
    assert!(matches!(worker.poll(), Some(LocalChange::Image(_))));
    // An expired offer never reaches `sent`; re-copying is a new revision.
    *revision.lock().unwrap() = 3;
    assert!(
        matches!(worker.poll(), Some(LocalChange::Image(_))),
        "re-copied image after an expired notification was lost"
    );
}
