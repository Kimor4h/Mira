use super::*;

#[test]
fn two_sessions_forward_once_without_echoing_to_the_origin() {
    let current = Arc::new(std::sync::Mutex::new("before".to_string()));
    let mut origin = ClipboardSync::simulated(current.clone());
    let mut other = ClipboardSync::simulated(current);
    assert!(origin.receive_remote("from A").unwrap());
    assert_eq!(origin.poll_for_send().unwrap(), None);
    assert!(
        matches!(other.poll_for_send().unwrap(), Some(Outgoing::Send { text, .. }) if text == "from A")
    );
    other.sent(hash_text("from A"));
    assert!(!other.receive_remote("from A").unwrap());
    assert_eq!(other.poll_for_send().unwrap(), None);
    assert_eq!(origin.poll_for_send().unwrap(), None);
}

#[test]
fn async_poll_returns_without_waiting_and_reports_new_text() {
    let current = Arc::new(std::sync::Mutex::new("before".to_string()));
    let mut sync = ClipboardSync::simulated(current.clone());
    *current.lock().unwrap() = "fresh".into();
    let deadline = Instant::now() + Duration::from_secs(2);
    let outgoing = loop {
        if let Some(result) = sync.poll_for_send_async().unwrap() {
            break result;
        }
        assert!(sync.poll_in_flight());
        assert!(Instant::now() < deadline, "async clipboard poll timed out");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(matches!(outgoing, Some(Outgoing::Send { text, .. }) if text == "fresh"));
    assert!(!sync.poll_in_flight());
    assert_eq!(sync.poll_for_send().unwrap(), None);
}

#[test]
fn outgoing_skips_duplicates_and_advances_sequence_in_range() {
    let mut state = SyncState::new(126);
    assert_eq!(
        state.outgoing("same text".into()),
        Some(Outgoing::Send {
            text: "same text".into(),
            sequence: 127,
        })
    );
    state.remember_sent(hash_text("same text"));
    assert_eq!(state.outgoing("same text".into()), None);
    assert_eq!(
        state.outgoing("next text".into()),
        Some(Outgoing::Send {
            text: "next text".into(),
            sequence: 1,
        })
    );
}

#[test]
fn incoming_deduplicates_echoes_but_accepts_new_content() {
    let mut state = SyncState::new(1);
    state.remember("from phone");
    assert!(!state.accepts_remote(&hash_text("from phone")));
    assert!(state.accepts_remote(&hash_text("different")));
    assert!(state.outgoing("local".into()).is_some());
    assert!(state.accepts_remote(&hash_text("local")));
    state.remember_sent(hash_text("local"));
    // A delayed echo of an earlier local copy is rejected even after newer edits.
    assert!(state.outgoing("newer".into()).is_some());
    state.remember_sent(hash_text("newer"));
    assert!(!state.accepts_remote(&hash_text("local")));
    assert!(!state.accepts_remote(&hash_text("newer")));
    // Copying local -> other -> local again is not an echo loop and is still sent.
    assert!(state.outgoing("local".into()).is_some());
}

#[test]
fn recent_sent_history_is_bounded() {
    let mut state = SyncState::new(1);
    for index in 0..RECENT_SENT {
        let text = format!("local-{index}");
        state.remember_sent(hash_text(&text));
    }
    assert!(state.was_sent_recently(&hash_text("local-0")));
    state.remember_sent(hash_text("fresh"));
    assert!(!state.was_sent_recently(&hash_text("local-0")));
    assert!(state.was_sent_recently(&hash_text("fresh")));
}

#[test]
fn delayed_transfers_never_publish_or_overwrite_new_local_text() {
    let current = std::sync::Arc::new(std::sync::Mutex::new("start".to_string()));
    let mut sync = ClipboardSync::simulated(current.clone());
    let long = "文".repeat(MAX_TEXT / 3);
    *current.lock().unwrap() = long.clone();
    assert!(matches!(
        sync.poll_for_send().unwrap(),
        Some(Outgoing::Send { .. })
    ));
    let stamp = sync.snapshot().unwrap();
    assert_eq!(sync.read_offer(hash_text(&long)).unwrap().unwrap(), long);
    *current.lock().unwrap() = "newer".into();
    assert!(sync.read_offer(hash_text(&long)).unwrap().is_none());
    assert!(!sync.receive_if_current("late", Some(stamp)).unwrap());
    assert_eq!(*current.lock().unwrap(), "newer");
    *current.lock().unwrap() = "x".repeat(MAX_TEXT + 1);
    assert_eq!(sync.poll_for_send().unwrap(), Some(Outgoing::Unsupported));
}

#[test]
fn inline_limit_counts_utf8_bytes_and_rejection_preserves_sequence() {
    let mut state = SyncState::new(127);
    let text = "猫".repeat(1024);
    assert_eq!(
        state.outgoing(format!("{text}!")),
        Some(Outgoing::Unsupported)
    );
    assert_eq!(
        state.outgoing(text.clone()),
        Some(Outgoing::Send { text, sequence: 1 })
    );
}

#[test]
fn oversized_text_is_never_prepared_for_transmission() {
    let mut state = SyncState::new(1);
    assert_eq!(
        state.outgoing("x".repeat(MAX_INLINE_TEXT + 1)),
        Some(Outgoing::Unsupported)
    );
}

#[test]
fn forked_sessions_share_one_worker_and_keep_backend_alive() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountedBackend {
        text: Arc<std::sync::Mutex<String>>,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for CountedBackend {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }
    impl Backend for CountedBackend {
        fn get_text(&mut self) -> Result<String, ClipboardError> {
            Ok(self.text.lock().unwrap().clone())
        }
        fn replace(&mut self, text: &str, stamp: Option<Stamp>) -> Result<Write, ClipboardError> {
            let mut current = self.text.lock().unwrap();
            replace_checked(Ok(current.clone()), None, stamp, text, |value| {
                *current = value.to_owned();
                Ok(())
            })
        }
    }

    let text = Arc::new(std::sync::Mutex::new("before".to_owned()));
    let opens = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let worker = super::worker::LocalClipboard::with_backend(MAX_TEXT, false, None, {
        let text = text.clone();
        let opens = opens.clone();
        let drops = drops.clone();
        move || {
            opens.fetch_add(1, Ordering::Relaxed);
            Some(CountedBackend {
                text: text.clone(),
                drops: drops.clone(),
            })
        }
    })
    .unwrap();
    let hub = ClipboardSync::from_worker_for_test(worker);
    // Backend is not opened until a session authenticates and calls begin_session.
    let mut a = hub.fork();
    let mut b = hub.fork();
    assert_eq!(opens.load(Ordering::Relaxed), 0);

    a.begin_session().unwrap();
    b.begin_session().unwrap();
    assert_eq!(opens.load(Ordering::Relaxed), 1);

    // Local copy is observed independently by both sessions.
    *text.lock().unwrap() = "local".into();
    assert!(matches!(
        a.poll_for_send().unwrap(),
        Some(Outgoing::Send { text, .. }) if text == "local"
    ));
    assert!(matches!(
        b.poll_for_send().unwrap(),
        Some(Outgoing::Send { text, .. }) if text == "local"
    ));

    // Remote write on A does not echo to A, and forwards once to B.
    assert!(a.receive_remote("from-a").unwrap());
    assert_eq!(a.poll_for_send().unwrap(), None);
    assert!(matches!(
        b.poll_for_send().unwrap(),
        Some(Outgoing::Send { text, .. }) if text == "from-a"
    ));

    // Dropping session A keeps the shared OS backend alive (preserving X11 ownership).
    drop(a);
    let mut c = hub.fork();
    c.begin_session().unwrap();
    assert_eq!(opens.load(Ordering::Relaxed), 1);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(b);
    drop(c);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(hub);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}
