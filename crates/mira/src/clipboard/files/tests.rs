use super::*;
use crate::clipboard::{ClipboardSync, Outgoing, Pending};
use std::sync::{Arc, Mutex};

fn wait<T>(pending: &mut Pending<T>) -> io::Result<T> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if let Some(result) = pending.poll() {
            return result;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background task timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn file(name: &str) -> FileData {
    FileData {
        name: name.into(),
        bytes: Zeroizing::new(b"test data".to_vec()),
    }
}

#[test]
fn files_reject_ambiguous_names_devices_and_unknown_types() {
    for bad in [
        "",
        ".secret.txt",
        "../outside.txt",
        "a/b.txt",
        "\\share\\a.pdf",
        "file:alt.txt",
        "NUL.txt",
        "com1 .pdf",
        "lpt³.zip",
        "CONIN$.pdf",
        "a\n.txt",
        "a\u{202e}.txt",
        "x.exe",
        "x.png",
        "x.lnk",
        "x.txt.",
        "exe.txt ",
        "\0a.txt",
    ] {
        assert!(kind(bad).is_none(), "{bad:?}");
    }
    assert!(kind(&format!("{}.txt", "a".repeat(237))).is_none());
    assert_eq!(kind("旅行 日志📷.TXT").unwrap().code, 189);
    assert_eq!(kind("账单.pdf").unwrap().mime, b"application/pdf");
}

#[test]
fn files_confine_sources_to_regular_direct_children() -> io::Result<()> {
    let outer = tempfile::tempdir()?;
    let dir = outer.path().join("shared");
    fs::create_dir(&dir)?;
    let folder = Folder::new(dir.clone())?;
    assert!(Folder::new(dir.join("..")).is_err());
    let outside = outer.path().join("private.txt");
    fs::write(&outside, b"private")?;
    assert!(folder.read(&outside).is_none());
    assert!(folder.read(&dir.join("../private.txt")).is_none());
    let item = dir.join("file.txt");
    let handle = fs::File::create(&item)?;
    assert!(folder.read(&item).is_none());
    handle.set_len(MAX_FILE as u64)?;
    assert_eq!(folder.read(&item).unwrap().bytes.len(), MAX_FILE);
    handle.set_len(MAX_FILE as u64 + 1)?;
    assert!(folder.read(&item).is_none());
    let sub = dir.join("sub.txt");
    fs::create_dir(&sub)?;
    fs::write(sub.join("a.txt"), b"text")?;
    assert!(folder.read(&sub).is_none());
    assert!(folder.read(&sub.join("a.txt")).is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = dir.join("link.txt");
        symlink(outside, &link)?;
        assert!(folder.read(&link).is_none());
        let linked_dir = outer.path().join("also-shared");
        symlink(&dir, &linked_dir)?;
        assert!(Folder::new(linked_dir).is_err());
    }
    Ok(())
}

#[test]
fn files_never_overwrite_and_bound_the_inbox() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = Folder::new(dir.path().to_owned())?;
    fs::write(dir.path().join("notes.txt"), b"mine")?;
    let data = file("notes.txt");
    assert!(folder.stage(&file("../notes.txt")).is_err());
    let a = folder.stage(&data)?;
    let b = folder.stage(&data)?;
    assert_ne!(a.path(), b.path());
    assert_eq!(fs::read(a.path())?, b"test data");
    assert_eq!(a.path().file_name().unwrap(), "notes.txt");
    assert_ne!(a.path().parent(), b.path().parent());
    assert_eq!(fs::read(dir.path().join("notes.txt"))?, b"mine");
    for i in 2..MAX_INBOX {
        fs::create_dir(dir.path().join(format!("{PREFIX}{i}")))?;
    }
    assert!(folder.stage(&data).is_err());
    Ok(())
}

#[test]
fn files_verify_offer_again_and_discard_stale_writes() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let original = dir.path().join("old.txt");
    fs::write(&original, b"old")?;
    let current = Arc::new(Mutex::new(original.clone()));
    let mut sync = ClipboardSync::simulated_files(dir.path(), current.clone());
    assert!(sync.poll_for_send()?.is_none());
    let path = dir.path().join("new.txt");
    fs::write(&path, b"new")?;
    *current.lock().unwrap() = path.clone();
    let Some(Outgoing::File { digest, .. }) = sync.poll_for_send()? else {
        panic!()
    };
    assert!(sync.poll_for_send()?.is_none());
    assert_eq!(&**sync.read_file(digest)?.unwrap().bytes, b"new");
    fs::write(&path, b"bad")?;
    assert!(sync.read_file(digest)?.is_none());
    let stamp = sync.snapshot()?;
    *current.lock().unwrap() = original.clone();
    assert!(sync.read_file(digest)?.is_none());
    let mut file = sync.stage_file(file("phone.txt"))?.unwrap();
    let staged = file.path.clone();
    assert!(!sync.receive_file(&mut file, stamp)?);
    drop(file);
    assert!(!staged.exists());
    assert_eq!(*current.lock().unwrap(), original);
    sync.begin_session()?;
    assert!(sync.poll_for_send()?.is_none());
    Ok(())
}

#[test]
fn file_list_blocks_old_text_tasks_before_next_poll() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut sync = ClipboardSync::simulated_files(
        root.path(),
        Arc::new(Mutex::new(root.path().join("notes.txt"))),
    );
    let digest = crate::clipboard::hash_text("old text");
    assert!(sync.read_offer(digest)?.is_none());
    assert!(!sync.receive_if_current("late", Some(crate::clipboard::Stamp::Digest(digest)))?);
    Ok(())
}

#[test]
fn files_disabled_and_echoes_cannot_stage_data() -> io::Result<()> {
    let disabled = ClipboardSync::simulated(Default::default());
    assert!(disabled.stage_file(file("notes.txt"))?.is_none());
    assert!(disabled.read_file([0; 32])?.is_none());
    let dir = tempfile::tempdir()?;
    let mut sync = ClipboardSync::simulated_files(dir.path(), Default::default());
    let data = file("notes.txt");
    sync.sent(data.digest());
    assert!(sync.stage_file(data)?.is_none());
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

#[test]
fn cancellation_cleans_only_the_exact_unmodified_received_file() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = Folder::new(dir.path().to_owned())?;
    let data = file("meeting.txt");

    let file = folder.stage(&data)?;
    let staged = file.path().to_owned();
    let sibling = staged.with_file_name("my-notes.txt");
    fs::write(&sibling, b"user added while waiting")?;
    drop(file);
    assert!(!staged.exists());
    assert_eq!(fs::read(&sibling)?, b"user added while waiting");
    assert!(
        staged.parent().unwrap().exists(),
        "directory still has user file"
    );

    let file = folder.stage(&data)?;
    let staged = file.path().to_owned();
    fs::write(&staged, b"user edited")?;
    drop(file);
    assert_eq!(fs::read(&staged)?, b"user edited");
    Ok(())
}

#[test]
fn modified_staged_file_is_never_published() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let before = dir.path().join("before.txt");
    fs::write(&before, b"before")?;
    let current = Arc::new(Mutex::new(before.clone()));
    let mut sync = ClipboardSync::simulated_files(dir.path(), current.clone());
    let stamp = sync.snapshot()?;
    let mut file = sync.stage_file(file("meeting.txt"))?.unwrap();
    let staged = file.path.clone();
    fs::write(&staged, b"edited while clipboard busy")?;
    assert!(sync.receive_file(&mut file, stamp).is_err());
    drop(file);
    assert_eq!(fs::read(&staged)?, b"edited while clipboard busy");
    assert_eq!(*current.lock().unwrap(), before);
    Ok(())
}

#[test]
fn inbox_full_is_rejected_before_request_and_during_staging() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    for index in 0..MAX_INBOX {
        fs::create_dir(dir.path().join(format!("{PREFIX}{index}")))?;
    }
    let sync = ClipboardSync::simulated_files(dir.path(), Arc::new(Mutex::new(PathBuf::new())));
    let mut preflight = sync.start_preflight_file()?;
    let error = wait(&mut preflight).unwrap_err();
    assert!(crate::clipboard::is_inbox_full(&error));
    let mut staging = sync.start_stage_file(file("meeting.txt"))?;
    let error = match wait(&mut staging) {
        Err(error) => error,
        Ok(_) => panic!("full inbox unexpectedly staged a file"),
    };
    assert!(crate::clipboard::is_inbox_full(&error));
    Ok(())
}

#[test]
fn incomplete_source_file_is_retried_after_backoff() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let initial = dir.path().join("initial.txt");
    fs::write(&initial, b"old")?;
    let current = Arc::new(Mutex::new(initial));
    let mut sync = ClipboardSync::simulated_files(dir.path(), current.clone());
    let target = dir.path().join("growing.txt");
    fs::write(&target, b"")?;
    *current.lock().unwrap() = target.clone();
    assert_eq!(sync.poll_for_send()?, Some(Outgoing::Cleared));
    for _ in 0..4 {
        assert!(sync.poll_for_send()?.is_none());
    }
    fs::write(&target, b"complete")?;
    let mut sent = false;
    for _ in 0..80 {
        if matches!(sync.poll_for_send()?, Some(Outgoing::File { .. })) {
            sent = true;
            break;
        }
    }
    assert!(sent, "transient file read failure was never retried");
    Ok(())
}

#[cfg(windows)]
#[test]
fn exclusively_busy_source_file_recovers_after_release() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let initial = dir.path().join("initial.txt");
    fs::write(&initial, b"old")?;
    let current = Arc::new(Mutex::new(initial));
    let mut sync = ClipboardSync::simulated_files(dir.path(), current.clone());
    let target = dir.path().join("busy.txt");
    fs::write(&target, b"complete")?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&target)?;
    *current.lock().unwrap() = target.clone();
    assert_eq!(sync.poll_for_send()?, Some(Outgoing::Cleared));
    for _ in 0..5 {
        assert!(sync.poll_for_send()?.is_none());
    }
    drop(lock);
    let mut sent = false;
    for _ in 0..80 {
        if matches!(sync.poll_for_send()?, Some(Outgoing::File { .. })) {
            sent = true;
            break;
        }
    }
    assert!(
        sent,
        "temporarily locked file was never retried after release"
    );
    Ok(())
}

#[test]
fn deleted_received_file_can_be_requested_again() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let before = dir.path().join("before.txt");
    fs::write(&before, b"old")?;
    let current = Arc::new(Mutex::new(before.clone()));
    let mut sync = ClipboardSync::simulated_files(dir.path(), current.clone());
    let stamp = sync.snapshot()?;
    let data = file("meeting.txt");
    let mut received = sync.stage_file(data.clone())?.unwrap();
    assert!(sync.receive_file(&mut received, stamp)?);
    let saved = received.path.clone();
    drop(received);
    assert!(saved.exists());
    fs::remove_file(&saved)?;
    let unsupported = dir.path().join("unsupported.exe");
    fs::write(&unsupported, b"other")?;
    *current.lock().unwrap() = unsupported;
    assert_eq!(sync.poll_for_send()?, Some(Outgoing::Unsupported));
    let second = sync.stage_file(data)?;
    assert!(
        second.is_some(),
        "same file discarded after the user deleted its copy"
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_folder_matches_case_insensitive_paths_and_rejects_traversal() -> io::Result<()> {
    let outer = tempfile::tempdir()?;
    let dir = outer.path().join("MiraShare");
    fs::create_dir(&dir)?;
    let file = dir.join("doc.pdf");
    fs::write(&file, b"pdf-bytes")?;

    let folder = Folder::new(dir.clone())?;
    let flipped: String = dir
        .to_str()
        .unwrap()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect();
    let alt_path = PathBuf::from(flipped).join("doc.pdf");
    assert_ne!(alt_path.parent(), Some(dir.as_path()));
    assert!(folder.contains(&alt_path));
    assert_eq!(
        folder.read(&alt_path).unwrap().bytes.as_slice(),
        b"pdf-bytes"
    );

    let traversal = dir.join("..").join("MiraShare").join("doc.pdf");
    assert!(!folder.contains(&traversal));
    assert!(folder.read(&traversal).is_none());
    Ok(())
}
