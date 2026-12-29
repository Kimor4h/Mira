use super::*;
use std::time::Duration;
use x509_cert::{
    builder::{
        Builder, CertificateBuilder,
        profile::{cabf::Root, devid::DevId},
    },
    der::DecodePem,
    time::Validity,
};

fn vault() -> Entry {
    crate::account::mock_entry()
}
fn session() -> Session {
    Session {
        sid: "miconnect".into(),
        user_id: "54321".into(),
        c_user_id: "synthetic".into(),
        ssecurity: STANDARD.encode(b"local"),
        service_token: "test".into(),
    }
}
fn issue(ca: &SigningKey, request: Option<&CertReq>) -> Certificate {
    let name = "CN=Test CA,O=Mira,C=CN".parse().unwrap();
    let validity = Validity::from_now(Duration::from_secs(3600)).unwrap();
    match request {
        None => CertificateBuilder::new(
            Root::new(false, name).unwrap(),
            42u32.into(),
            validity,
            SubjectPublicKeyInfoOwned::from_key(ca.verifying_key()).unwrap(),
        )
        .unwrap()
        .build::<_, p256::ecdsa::DerSignature>(ca),
        Some(csr) => CertificateBuilder::new(
            DevId::new(name, csr.info.subject.clone(), None).unwrap(),
            42u32.into(),
            validity,
            csr.info.public_key.clone(),
        )
        .unwrap()
        .build::<_, p256::ecdsa::DerSignature>(ca),
    }
    .unwrap()
}
fn parse_request(bytes: &[u8]) -> CertReq {
    let json: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    assert!(bytes.ends_with(b"\n"));
    assert_eq!(json["deviceType"], 14);
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(json["did"].as_str().unwrap())
            .unwrap()
            .len(),
        4
    );
    let req = CertReq::from_pem(json["csr"].as_str().unwrap()).unwrap();
    assert!(req.info.attributes.is_empty());
    let key = VerifyingKey::from_public_key_der(&req.info.public_key.to_der().unwrap()).unwrap();
    let sig = Signature::from_der(req.signature.as_bytes().unwrap()).unwrap();
    key.verify(&req.info.to_der().unwrap(), &sig).unwrap();
    req
}

#[test]
fn peer_certificate_requires_same_account_and_expected_type() {
    use crate::discovery::PeerKind;
    let ca = Identity::new("CA").unwrap().signer().unwrap();
    let client = Identity::new("owner").unwrap();
    let phone = Identity::new("owner").unwrap();
    let mut csr = parse_request(&phone.request().unwrap());
    let mut creds = Credentials {
        uid: "owner".into(),
        did: [0; 4],
        signer: client.signer().unwrap(),
        leaf: vec![],
        anchor: issue(&ca, None),
    };
    let computer = issue(&ca, Some(&csr)).to_der().unwrap();
    assert!(creds.peer_key(&computer, PeerKind(1)).is_err());
    assert!(creds.peer_key(&computer, PeerKind(14)).is_ok());
    let own = issue(&ca, Some(&parse_request(&client.request().unwrap())))
        .to_der()
        .unwrap();
    assert!(creds.peer_key(&own, PeerKind(14)).is_err());
    csr.info.subject = format!("CN=lyra.{}.{}.99", phone.owner, phone.did)
        .parse()
        .unwrap();
    let other = issue(&ca, Some(&csr)).to_der().unwrap();
    assert!(creds.peer_key(&other, PeerKind(99)).is_ok());
    assert!(creds.peer_key(&other, PeerKind(2)).is_err());
    csr.info.subject = format!("CN=lyra.{}.{}.1", phone.owner, phone.did)
        .parse()
        .unwrap();
    let der = issue(&ca, Some(&csr)).to_der().unwrap();
    assert_eq!(
        creds.peer_key(&der, PeerKind(1)).unwrap(),
        *phone.signer().unwrap().verifying_key()
    );
    assert!(creds.peer_key(&der, PeerKind(2)).is_err());
    csr.info.subject = format!("CN=lyra.{}.{}.2", phone.owner, phone.did)
        .parse()
        .unwrap();
    let tablet = issue(&ca, Some(&csr)).to_der().unwrap();
    assert!(creds.peer_key(&tablet, PeerKind(2)).is_ok());
    assert!(creds.peer_key(&tablet, PeerKind(1)).is_err());
    creds.uid = "unrelated".into();
    assert!(creds.peer_key(&tablet, PeerKind(2)).is_err());
    assert!(creds.peer_key(&der, PeerKind(1)).is_err());
    assert!(creds.peer_key(&der[..der.len() - 1], PeerKind(1)).is_err());
}

#[test]
fn recovery_owner_mismatch_is_read_only() {
    let store = vault();
    let session = session();
    let ca = Identity::new("CA").unwrap().signer().unwrap();
    run(
        Action::Enroll,
        Some(&session),
        &store,
        |_, ep, data| match ep {
            Endpoint::Account => Ok(issue(&ca, None)),
            Endpoint::Device => Ok(issue(&ca, Some(&parse_request(data)))),
        },
    )
    .unwrap();
    let creds = Credentials::load_for(&session, &store).unwrap().credentials;
    let check = |grant| {
        creds
            .matches_snapshot(&session, Identity::read(&store).unwrap(), grant)
            .unwrap()
    };
    assert!(check(None));
    assert!(!check(Some([9; 32])));
    Identity::new("different-account")
        .unwrap()
        .save(&store)
        .unwrap();
    let original = Zeroizing::new(store.get_secret().unwrap());
    assert!(!check(None));
    assert!(original.as_slice() == Zeroizing::new(store.get_secret().unwrap()).as_slice());
    // Explicit account management retains cleanup semantics.
    assert!(Identity::load(&store, &session.user_id).unwrap().is_none());
    assert!(matches!(store.get_secret(), Err(keyring::Error::NoEntry)));
}

#[test]
fn check_does_not_enroll_and_status_requires_no_network() {
    let store = vault();
    let session = session();
    let ca = Identity::new("CA").unwrap().signer().unwrap();
    let report = run(
        Action::Check,
        Some(&session),
        &store,
        |_, endpoint, body| {
            assert!(matches!(endpoint, Endpoint::Account));
            assert_eq!(body, b"{}\n");
            Ok(issue(&ca, None))
        },
    )
    .unwrap();
    assert!(report.account_checked && !report.device_ready);
    assert!(Identity::load(&store, &session.user_id).unwrap().is_none());
    assert!(run(Action::Enroll, None, &store, |_, _, _| panic!()).is_err());
    let empty = run(Action::Status, None, &store, |_, _, _| panic!()).unwrap();
    assert!(!empty.session_saved);
}

fn exercise_enrollment(store: &Entry) {
    let session = session();
    let ca = Identity::new("CA").unwrap().signer().unwrap();
    let mut first = Vec::new();
    let failed = run(
        Action::Enroll,
        Some(&session),
        store,
        |_, ep, data| match ep {
            Endpoint::Account => Ok(issue(&ca, None)),
            Endpoint::Device => {
                first = data.to_vec();
                Err(io::Error::other("test timeout"))
            }
        },
    );
    assert!(failed.is_err());
    let pending = run(Action::Status, Some(&session), store, |_, _, _| panic!()).unwrap();
    assert!(!pending.device_ready);
    let result = run(
        Action::Enroll,
        Some(&session),
        store,
        |_, ep, data| match ep {
            Endpoint::Account => Ok(issue(&ca, None)),
            Endpoint::Device => {
                let request = parse_request(data);
                assert_eq!(request.info, parse_request(&first).info);
                Ok(issue(&ca, Some(&request)))
            }
        },
    )
    .unwrap();
    assert!(result.enrolled_now && result.device_ready);
    let mut id = Identity::load(store, &session.user_id).unwrap().unwrap();
    assert!(id.sharing.is_none());
    id.sharing = Some([9; 32]);
    id.save(store).unwrap();
    assert!(
        enroll(
            Action::Enroll,
            Some(&session),
            store,
            |_, _, _| Err(io::Error::other("offline")),
            true
        )
        .is_err()
    );
    let still_valid = Credentials::load_for(&session, store).unwrap();
    assert_eq!(still_valid.sharing, Some([9; 32]));
    assert_eq!(Some(still_valid.expires), result.valid_until_unix);
    for action in [Action::Status, Action::Enroll] {
        let cached = run(action, Some(&session), store, |_, _, _| {
            panic!("unexpected network call")
        })
        .unwrap();
        assert!(cached.device_ready && !cached.enrolled_now);
        assert_eq!(cached.valid_until_unix, result.valid_until_unix);
        assert!(!serde_json::to_string(&cached).unwrap().contains("user_id"));
    }
    assert!(
        Identity::load(store, "different-account")
            .unwrap()
            .is_none()
    );
    assert!(Identity::load(store, &session.user_id).unwrap().is_none());
    assert!(
        Identity::new("different-account")
            .unwrap()
            .sharing
            .is_none()
    );
    remove(store).unwrap();
    assert!(Identity::load(store, &session.user_id).unwrap().is_none());
}

#[test]
fn retries_reuse_key_and_cached_pair_is_bound_to_user() {
    exercise_enrollment(&vault());
}

#[test]
fn sharing_matches_tracks_session_identity_and_exact_scope() {
    let store = vault();
    let session = session();
    let scope_a = [0x11; 32];
    let scope_b = [0x22; 32];
    assert!(!sharing_matches(None, &store, scope_a).unwrap());
    assert!(!sharing_matches(Some(&session), &store, scope_a).unwrap());

    let mut id = Identity::new(&session.user_id).unwrap();
    assert!(can_authorize_with(None, &store).is_err());
    assert!(can_authorize_with(Some(&session), &store).is_err());
    id.save(&store).unwrap();
    assert!(can_authorize_with(Some(&session), &store).is_ok());
    assert!(!sharing_matches(Some(&session), &store, scope_a).unwrap());

    id.sharing = Some(scope_a);
    id.save(&store).unwrap();
    assert!(sharing_matches(Some(&session), &store, scope_a).unwrap());
    assert!(!sharing_matches(Some(&session), &store, scope_b).unwrap());

    let mut other = self::session();
    other.user_id = "99999".into();
    assert!(!sharing_matches(Some(&other), &store, scope_a).unwrap());
}

#[test]
fn rejects_wrong_key_wrong_subject_and_wrong_issuer_signature() {
    let id = Identity::new("owner").unwrap();
    let other = Identity::new("another").unwrap();
    let issuer = other.signer().unwrap();
    let anchor = issue(&issuer, None);
    let mut req = parse_request(&id.request().unwrap());
    let leaf = issue(&issuer, Some(&req));
    assert!(verify(&id, &anchor, &leaf).unwrap().is_some());
    assert!(verify(&other, &anchor, &leaf).is_err());
    assert!(verify(&id, &issue(&id.signer().unwrap(), None), &leaf).is_err());
    req.info.subject = "CN=wrong".parse().unwrap();
    assert!(verify(&id, &anchor, &issue(&issuer, Some(&req))).is_err());
}

#[test]
#[ignore = "opt-in OS credential test with synthetic certificates only"]
fn cert_vault() {
    if std::env::var("MIRA_TEST_VAULT").as_deref() != Ok("1") {
        return;
    }
    let store = crate::account::vault_entry(
        &format!("mira.test.certs.{}", std::process::id()),
        "fixture",
    )
    .unwrap();
    assert!(matches!(store.get_secret(), Err(keyring::Error::NoEntry)));
    exercise_enrollment(&store);
}

#[test]
fn pending_identity_without_sharing_loads_without_grant_or_rewrite() {
    let store = vault();
    let record = serde_json::json!({
        "did": "YWJjZA",
        "owner": URL_SAFE_NO_PAD.encode(Sha256::digest(b"YWJjZA817")),
        "key": STANDARD.encode([37;32]),
        "certs": null
    });
    let bytes = serde_json::to_vec_pretty(&record).unwrap();
    store.set_secret(&bytes).unwrap();
    let id = Identity::load(&store, "817").unwrap().unwrap();
    assert_eq!(id.did, "YWJjZA");
    assert!(id.certs.is_none() && id.sharing.is_none());
    assert_eq!(store.get_secret().unwrap(), bytes);
    assert!(Identity::load(&store, "818").unwrap().is_none());
    assert!(matches!(store.get_secret(), Err(keyring::Error::NoEntry)));
}
