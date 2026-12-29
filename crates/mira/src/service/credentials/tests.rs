use super::*;
use crate::lyra::tests::{test_ca, test_leaf};
use p256::ecdsa::SigningKey;
use x509_cert::{Certificate, der::Decode};

fn prepared() -> Prepared {
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    Prepared {
        credentials: Credentials {
            uid: "1234567".into(),
            did: [1, 2, 3, 4],
            leaf: test_leaf(&ca, "client", &signer),
            signer,
            anchor: Certificate::from_der(&der).unwrap(),
        },
        expires: now() + 3600,
        sharing: Some([1; 32]),
    }
}

#[test]
fn locked_vault_recovers_and_shutdown_interrupts_long_renewal_wait() {
    let (tx, rx) = mpsc::channel();
    let (cancel, stop) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut locked = true;
        maintain(tx, stop, |renew| {
            assert!(!renew);
            if std::mem::take(&mut locked) {
                Err(io::Error::other("vault locked"))
            } else {
                Ok(prepared())
            }
        });
    });
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(3)),
        Ok(Update::Retry(_))
    ));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(5)),
        Ok(Update::Loaded(_))
    ));
    drop(cancel);
    worker.join().unwrap();
}

#[test]
fn missing_or_corrupt_local_credentials_are_not_retried() {
    for kind in [io::ErrorKind::NotFound, io::ErrorKind::InvalidData] {
        let (tx, rx) = mpsc::channel();
        maintain(tx, mpsc::channel().1, |_| Err(kind.into()));
        assert!(matches!(rx.recv(), Ok(Update::Fatal(error)) if error.kind() == kind));
    }
}

#[test]
fn renewal_failure_keeps_valid_credentials_until_expiry() {
    assert_eq!(renewal_delay(4100, 500), Duration::from_secs(3300));
    assert_eq!(renewal_delay(510, 500), Duration::from_secs(10));
    let (tx, rx) = mpsc::channel();
    let mut cache = Cache::new(prepared(), rx, mpsc::channel().0);
    let original = cache.current().unwrap();
    tx.send(Update::Retry(Duration::from_secs(1))).unwrap();
    assert!(Arc::ptr_eq(&original, &cache.current().unwrap()));
    cache.expires = 0;
    assert!(cache.current().is_err());
    tx.send(Update::Loaded(Box::new(prepared()))).unwrap();
    assert!(!Arc::ptr_eq(&original, &cache.current().unwrap()));
    let mut changed = prepared();
    changed.credentials.uid = "different".into();
    tx.send(Update::Loaded(Box::new(changed))).unwrap();
    assert!(cache.current().is_err());
}

#[test]
fn absent_or_mismatched_consent_disables_all_background_sharing() {
    for grant in [None, Some([2; 32]), Some([1; 32])] {
        let expected = grant == Some([1; 32]);
        let options = ClipboardMode::Images { long_text: true }
            .with_files(Some("private".into()))
            .require_approval([1; 32])
            .resolve(grant, &mut |event| {
                assert_eq!(event, Event::Sharing { enabled: expected });
                Ok(())
            })
            .unwrap();
        assert_eq!(options.mode != ClipboardMode::Off, expected);
        assert_eq!(options.files.is_some(), expected);
    }
}
