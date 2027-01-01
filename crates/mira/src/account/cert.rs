//! Local Lyra identity and certificate enrollment. The private key never leaves the host.
mod idm;
#[cfg(test)]
mod tests;

use super::{Session, VAULT, entry, load, remove};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use idm::Endpoint;
use keyring::Entry;
use p256::{
    ecdsa::{
        Signature, SigningKey, VerifyingKey,
        signature::{Signer, Verifier},
    },
    pkcs8::DecodePublicKey,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io,
    time::{SystemTime, UNIX_EPOCH},
};
use x509_cert::{
    Certificate,
    der::{Decode, Encode, EncodePem, asn1::BitString, pem::LineEnding},
    request::{CertReq, CertReqInfo},
    spki::{DynSignatureAlgorithmIdentifier, SubjectPublicKeyInfoOwned},
};
use zeroize::{Zeroize, Zeroizing};

use crate::random;
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "证书或设备身份格式无效")
}
fn store() -> io::Result<Entry> {
    super::vault_entry("mira.xiaomi.miconnect", "identity-v1").map_err(|_| io::Error::other(VAULT))
}
pub(super) fn clear() -> io::Result<()> {
    remove(&store()?)
}

// A single vault write commits both certificates together. The pending record
// preserves the same key and DID if the server times out during issuance.
#[derive(Serialize, Deserialize)]
struct Identity {
    did: String,
    key: String,
    owner: String,
    certs: Option<[String; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sharing: Option<[u8; 32]>,
}
impl Drop for Identity {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}
fn owner(did: &str, user: &str) -> String {
    let digest = Sha256::new()
        .chain_update(did)
        .chain_update(user)
        .finalize();
    URL_SAFE_NO_PAD.encode(digest)
}
impl Identity {
    fn new(user: &str) -> io::Result<Self> {
        let did = URL_SAFE_NO_PAD.encode(random::<4>()?);
        let raw = Zeroizing::new(random::<32>()?);
        SigningKey::from_slice(&*raw).map_err(|_| invalid())?;
        Ok(Self {
            owner: owner(&did, user),
            did,
            key: STANDARD.encode(raw.as_slice()),
            certs: None,
            sharing: None,
        })
    }
    fn read(vault: &Entry) -> io::Result<Option<Self>> {
        let bytes = match vault.get_secret() {
            Ok(s) => Zeroizing::new(s),
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(_) => return Err(io::Error::other(VAULT)),
        };
        let id: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if URL_SAFE_NO_PAD
            .decode(&id.did)
            .map_err(|_| invalid())?
            .len()
            != 4
        {
            return Err(invalid());
        }
        Ok(Some(id))
    }
    fn load(vault: &Entry, user: &str) -> io::Result<Option<Self>> {
        let Some(id) = Self::read(vault)? else {
            return Ok(None);
        };
        if id.owner != owner(&id.did, user) {
            // The session now belongs to another account; drop the stale identity
            // instead of leaving the previous account's device key in the vault.
            remove(vault)?;
            return Ok(None);
        }
        id.signer()?;
        Ok(Some(id))
    }
    fn save(&self, vault: &Entry) -> io::Result<()> {
        let data = Zeroizing::new(serde_json::to_vec(self).map_err(|_| invalid())?);
        vault.set_secret(&data).map_err(|_| io::Error::other(VAULT))
    }
    fn signer(&self) -> io::Result<SigningKey> {
        let raw = Zeroizing::new(STANDARD.decode(&self.key).map_err(|_| invalid())?);
        SigningKey::from_slice(&raw).map_err(|_| invalid())
    }
    fn cn(&self) -> String {
        format!("lyra.{}.{}.14", self.owner, self.did)
    }
    fn certificate_request(&self) -> io::Result<CertReq> {
        let key = self.signer()?;
        let subject = format!("CN={}", self.cn()).parse().map_err(|_| invalid())?;
        let public_key =
            SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).map_err(|_| invalid())?;
        // The IDM profile requires an empty PKCS#10 attribute set.
        let info = CertReqInfo {
            subject,
            public_key,
            version: Default::default(),
            attributes: Default::default(),
        };
        let input = info.to_der().map_err(|_| invalid())?;
        let signed: Signature = key.try_sign(&input).map_err(|_| invalid())?;
        let algorithm = key
            .signature_algorithm_identifier()
            .map_err(|_| invalid())?;
        let signature = BitString::from_bytes(signed.to_der().as_bytes()).map_err(|_| invalid())?;
        Ok(CertReq {
            info,
            algorithm,
            signature,
        })
    }
    fn request(&self) -> io::Result<Vec<u8>> {
        let csr = self
            .certificate_request()?
            .to_pem(LineEnding::LF)
            .map_err(|_| invalid())?;
        let enrollment = serde_json::json!({"csr":csr,"deviceType":14,"did":self.did,"preDid":"","preUid":0,"uniDid":""});
        let mut body = Vec::new();
        serde_json::to_writer(&mut body, &enrollment).map_err(|_| invalid())?;
        body.push(b'\n');
        Ok(body)
    }
    fn cached(&self) -> io::Result<Option<u64>> {
        let Some([ca, leaf]) = &self.certs else {
            return Ok(None);
        };
        let decode = |s: &str| {
            Certificate::from_der(&STANDARD.decode(s).map_err(|_| invalid())?)
                .map_err(|_| invalid())
        };
        verify(self, &decode(ca)?, &decode(leaf)?)
    }
}

fn public_key(cert: &Certificate) -> io::Result<VerifyingKey> {
    let der = cert
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .map_err(|_| invalid())?;
    VerifyingKey::from_public_key_der(&der).map_err(|_| invalid())
}
fn expiry(cert: &Certificate) -> io::Result<Option<u64>> {
    let validity = cert.tbs_certificate().validity();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    if now < validity.not_before.to_unix_duration() {
        return Err(io::Error::other("证书尚未生效，请校准系统时间"));
    }
    let end = validity.not_after.to_unix_duration();
    Ok((now < end).then_some(end.as_secs()))
}
fn verify(id: &Identity, ca: &Certificate, leaf: &Certificate) -> io::Result<Option<u64>> {
    if public_key(leaf)? != *id.signer()?.verifying_key() || common_name(leaf)? != id.cn() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "设备证书与本地密钥或账号不匹配",
        ));
    }
    verify_issued(ca, leaf)
}

fn common_name(leaf: &Certificate) -> io::Result<&str> {
    let mut names = leaf
        .tbs_certificate()
        .subject()
        .iter()
        .filter(|a| a.oid == x509_cert::der::oid::db::rfc4519::COMMON_NAME);
    let cn = names.next().ok_or_else(invalid)?;
    if names.next().is_some() {
        return Err(invalid());
    }
    std::str::from_utf8(cn.value.value()).map_err(|_| invalid())
}

fn verify_issued(ca: &Certificate, leaf: &Certificate) -> io::Result<Option<u64>> {
    let signed = leaf.tbs_certificate();
    let mismatch = || io::Error::new(io::ErrorKind::InvalidData, "设备证书签发者或算法不匹配");
    if signed.issuer() != ca.tbs_certificate().subject()
        || signed.signature() != leaf.signature_algorithm()
    {
        return Err(mismatch());
    }
    let issuer = public_key(ca)?;
    let expected = issuer
        .signature_algorithm_identifier()
        .map_err(|_| invalid())?;
    if &expected != signed.signature() {
        return Err(mismatch());
    }
    let raw = leaf.signature().as_bytes().ok_or_else(invalid)?;
    let signature = Signature::from_der(raw).map_err(|_| invalid())?;
    let content = signed.to_der().map_err(|_| invalid())?;
    issuer
        .verify(&content, &signature)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "设备证书签名校验失败"))?;
    match (expiry(ca)?, expiry(leaf)?) {
        (Some(parent), Some(child)) => Ok(Some(parent.min(child))),
        _ => Ok(None),
    }
}

/// Opaque account identity for detecting session changes during a consent transaction.
pub fn account_fingerprint() -> io::Result<Option<[u8; 32]>> {
    Ok(load(&entry()?)?.map(|session| {
        Sha256::new()
            .chain_update(b"mira-account-fp:v1\0")
            .chain_update(session.user_id.as_bytes())
            .finalize()
            .into()
    }))
}

/// Persist explicit consent alongside the account-specific device identity.
pub fn authorize_sharing(scope: [u8; 32]) -> io::Result<()> {
    authorize_sharing_with_guard(scope, &crate::service::acquire_guard()?)
}

/// Write consent without reacquiring the service lock held by the caller.
pub fn authorize_sharing_with_guard(
    scope: [u8; 32],
    _guard: &crate::service::ServiceGuard,
) -> io::Result<()> {
    let session = load(&entry()?)?.ok_or_else(missing_session)?;
    let vault = store()?;
    let mut id = Identity::load(&vault, &session.user_id)?
        .ok_or_else(|| io::Error::other("请先运行 mira cert enroll"))?;
    id.sharing = Some(scope);
    id.save(&vault)
}

fn can_authorize_with(session: Option<&Session>, vault: &Entry) -> io::Result<()> {
    let session = session.ok_or_else(missing_session)?;
    Identity::load(vault, &session.user_id)?
        .ok_or_else(|| io::Error::other("请先运行 mira cert enroll"))?;
    Ok(())
}

/// Checks locally whether the account session and enrolled device identity exist
/// so callers can fail fast before stopping a daemon or mutating configuration.
pub fn can_authorize_sharing() -> io::Result<()> {
    can_authorize_with(load(&entry()?)?.as_ref(), &store()?)
}

fn sharing_matches(session: Option<&Session>, vault: &Entry, scope: [u8; 32]) -> io::Result<bool> {
    let Some(session) = session else {
        return Ok(false);
    };
    let Some(id) = Identity::load(vault, &session.user_id)? else {
        return Ok(false);
    };
    Ok(id.sharing == Some(scope))
}

/// Check locally whether the saved sharing consent matches `scope`.
pub fn sharing_authorized(scope: [u8; 32]) -> io::Result<bool> {
    sharing_matches(load(&entry()?)?.as_ref(), &store()?, scope)
}

fn missing_session() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "请先运行 mira login")
}

pub(crate) struct Prepared {
    pub credentials: Credentials,
    pub expires: u64,
    pub sharing: Option<[u8; 32]>,
}

pub(crate) struct Credentials {
    pub uid: String,
    pub did: [u8; 4],
    pub signer: SigningKey,
    pub leaf: Vec<u8>,
    pub anchor: Certificate,
}

impl Credentials {
    /// Re-read local identity and consent without renewing or enrolling on a retry.
    pub(crate) fn still_authorized(&self, sharing: Option<[u8; 32]>) -> io::Result<bool> {
        let session = load(&entry()?)?.ok_or_else(missing_session)?;
        self.matches_snapshot(&session, Identity::read(&store()?)?, sharing)
    }

    // No vault handle here: a recovery attempt cannot clean up, renew or save.
    fn matches_snapshot(
        &self,
        session: &Session,
        id: Option<Identity>,
        sharing: Option<[u8; 32]>,
    ) -> io::Result<bool> {
        let Some(id) = id else { return Ok(false) };
        if session.user_id != self.uid || id.owner != owner(&id.did, &session.user_id) {
            return Ok(false);
        }
        let current = Self::from_identity(session, id)?;
        Ok(current.sharing == sharing
            && current.credentials.did == self.did
            && current.credentials.signer.verifying_key() == self.signer.verifying_key()
            && current.credentials.anchor == self.anchor)
    }

    pub(crate) fn ensure() -> io::Result<Self> {
        Ok(Self::prepare()?.credentials)
    }

    pub(crate) fn prepare() -> io::Result<Prepared> {
        Self::prepare_inner(false)
    }

    pub(crate) fn renew() -> io::Result<Prepared> {
        Self::prepare_inner(true)
    }

    fn prepare_inner(renew: bool) -> io::Result<Prepared> {
        let session = load(&entry()?)?.ok_or_else(missing_session)?;
        let vault = store()?;
        enroll(Action::Enroll, Some(&session), &vault, idm::fetch, renew)?;
        Self::load_for(&session, &vault)
    }

    fn load_for(session: &Session, vault: &Entry) -> io::Result<Prepared> {
        let missing = || io::Error::other("请先运行 mira cert enroll 申请有效证书");
        let id = Identity::load(vault, &session.user_id)?.ok_or_else(missing)?;
        Self::from_identity(session, id)
    }

    fn from_identity(session: &Session, id: Identity) -> io::Result<Prepared> {
        let missing = || io::Error::other("请先运行 mira cert enroll 申请有效证书");
        let expires = id.cached()?.ok_or_else(missing)?;
        let [ca, leaf] = id.certs.as_ref().ok_or_else(missing)?;
        Ok(Prepared {
            expires,
            sharing: id.sharing,
            credentials: Self {
                uid: session.user_id.clone(),
                did: URL_SAFE_NO_PAD
                    .decode(&id.did)
                    .map_err(|_| invalid())?
                    .try_into()
                    .map_err(|_| invalid())?,
                signer: id.signer()?,
                leaf: STANDARD.decode(leaf).map_err(|_| invalid())?,
                anchor: Certificate::from_der(&STANDARD.decode(ca).map_err(|_| invalid())?)
                    .map_err(|_| invalid())?,
            },
        })
    }

    pub(crate) fn peer_key(
        &self,
        der: &[u8],
        kind: crate::discovery::PeerKind,
    ) -> io::Result<VerifyingKey> {
        let cert = Certificate::from_der(der).map_err(|_| invalid())?;
        verify_issued(&self.anchor, &cert)?.ok_or_else(|| io::Error::other("对端证书已过期"))?;
        let name = common_name(&cert)?;
        let malformed = || io::Error::other("对端设备证书格式无效");
        let identity = name.strip_prefix("lyra.").ok_or_else(malformed)?;
        let (account, device) = identity.split_once('.').ok_or_else(malformed)?;
        let (encoded, role) = device.split_once('.').ok_or_else(malformed)?;
        if role.contains('.') {
            return Err(malformed());
        }
        if role != kind.0.to_string() {
            return Err(io::Error::other("证书设备类型与广播不一致"));
        }
        let raw = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
        if !(4..=128).contains(&raw.len()) || owner(encoded, &self.uid) != account {
            return Err(io::Error::other("对端证书与当前账号不匹配"));
        }
        let key = public_key(&cert)?;
        if key == *self.signer.verifying_key() {
            return Err(io::Error::other("不能连接本机设备身份"));
        }
        Ok(key)
    }
}

#[derive(Serialize)]
pub struct Status {
    pub session_saved: bool,
    pub account_checked: bool,
    pub device_ready: bool,
    pub enrolled_now: bool,
    pub valid_until_unix: Option<u64>,
}
#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Status,
    Check,
    Enroll,
}

fn run(
    action: Action,
    session: Option<&Session>,
    vault: &Entry,
    fetch: impl FnMut(&Session, Endpoint, &[u8]) -> io::Result<Certificate>,
) -> io::Result<Status> {
    enroll(action, session, vault, fetch, false)
}

fn enroll(
    action: Action,
    session: Option<&Session>,
    vault: &Entry,
    mut fetch: impl FnMut(&Session, Endpoint, &[u8]) -> io::Result<Certificate>,
    renew: bool,
) -> io::Result<Status> {
    let mut result = Status {
        session_saved: session.is_some(),
        account_checked: false,
        device_ready: false,
        enrolled_now: false,
        valid_until_unix: None,
    };
    let Some(session) = session else {
        return if action == Action::Status {
            Ok(result)
        } else {
            Err(io::Error::other("请先运行 mira login"))
        };
    };
    let id = Identity::load(vault, &session.user_id)?;
    if let Some(id) = &id {
        result.valid_until_unix = id.cached()?;
        result.device_ready = result.valid_until_unix.is_some();
    }
    if action == Action::Status || (action == Action::Enroll && result.device_ready && !renew) {
        return Ok(result);
    }
    let ca = fetch(session, Endpoint::Account, b"{}\n")?;
    public_key(&ca)?;
    expiry(&ca)?.ok_or_else(|| io::Error::other("账号证书已过期"))?;
    result.account_checked = true;
    if action == Action::Check {
        return Ok(result);
    }
    let mut id = match id {
        Some(id) => id,
        None => {
            let id = Identity::new(&session.user_id)?;
            id.save(vault)?;
            id
        }
    };
    let leaf = fetch(session, Endpoint::Device, &id.request()?)?;
    let end = verify(&id, &ca, &leaf)?.ok_or_else(|| io::Error::other("设备证书已过期"))?;
    // Do not replace a still valid certificate with one expiring sooner.
    if renew
        && result
            .valid_until_unix
            .is_some_and(|current| end <= current)
    {
        return Ok(result);
    }
    let encode = |cert: Certificate| {
        cert.to_der()
            .map(|d| STANDARD.encode(d))
            .map_err(|_| invalid())
    };
    id.certs = Some([encode(ca)?, encode(leaf)?]);
    id.save(vault)?;
    result.valid_until_unix = Some(end);
    result.device_ready = true;
    result.enrolled_now = true;
    Ok(result)
}

/// Only Enroll may send a device signing request. Status is entirely local.
pub fn certificates(action: Action) -> io::Result<Status> {
    run(action, load(&entry()?)?.as_ref(), &store()?, idm::fetch)
}
