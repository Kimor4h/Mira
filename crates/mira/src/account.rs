//! Xiaomi QR sign-in. Only the miconnect session reaches the OS credential store.
pub mod cert;

use base64::{Engine, engine::general_purpose::STANDARD};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use ureq::{
    Agent,
    http::{HeaderMap, Uri},
    tls::{RootCerts, TlsConfig, TlsProvider},
};
use zeroize::{Zeroize, Zeroizing};

#[cfg(test)]
mod tests;

const START: &str = "https://account.xiaomi.com/longPolling/loginUrl?sid=miconnect&_json=true";
const REQUEST_LIMIT: Duration = Duration::from_secs(15);
const MAX_AGE: Duration = Duration::from_secs(300);
const INVALID: &str = "小米账号服务响应格式异常";
const EXPIRED: &str = "扫码等待已超时，请重新运行 mira login";
const VAULT: &str = "无法访问 Mira 的系统凭据库，请检查权限或解锁密钥环";

// Never derive Debug for values containing a grant, polling URL or token.
#[derive(Serialize, Deserialize)]
struct Session {
    sid: String,
    user_id: String,
    c_user_id: String,
    ssecurity: String,
    service_token: String,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.ssecurity.zeroize();
        self.service_token.zeroize();
        self.c_user_id.zeroize();
    }
}

fn valid_cookie(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic() && b != b';')
}

impl Session {
    fn valid(&self) -> bool {
        self.sid == "miconnect"
            && !self.user_id.is_empty()
            && self.user_id.bytes().all(|b| b.is_ascii_digit())
            && valid_cookie(&self.service_token)
            && valid_cookie(&self.c_user_id)
            && !self.ssecurity.is_empty()
            && STANDARD.decode(&self.ssecurity).is_ok()
    }
}

fn vault_entry(service: &str, user: &str) -> keyring::Result<Entry> {
    #[cfg(target_os = "linux")]
    use dbus_secret_service_keyring_store::Store;
    #[cfg(windows)]
    use windows_native_keyring_store::Store;

    let store: std::sync::Arc<keyring::CredentialStore> = Store::new()?;
    // Match keyring 3's lookup attributes when opening existing credentials.
    #[cfg(target_os = "linux")]
    let modifiers = std::collections::HashMap::from([("target", "default")]);
    #[cfg(windows)]
    let modifiers = std::collections::HashMap::new();
    Entry::new_in_store_with_modifiers(&store, service, user, &modifiers)
}

#[cfg(test)]
fn mock_entry() -> Entry {
    let store: std::sync::Arc<keyring::CredentialStore> = keyring::mock::Store::new().unwrap();
    Entry::new_in_store(&store, "mock", "test").unwrap()
}

fn entry() -> io::Result<Entry> {
    vault_entry("mira.xiaomi.miconnect", "session-v1").map_err(|_| io::Error::other(VAULT))
}

fn load(store: &Entry) -> io::Result<Option<Session>> {
    let bytes = match store.get_secret() {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(_) => return Err(io::Error::other(VAULT)),
    };
    serde_json::from_slice::<Session>(&bytes)
        .ok()
        .filter(Session::valid)
        .map(Some)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Mira 本地凭据损坏，请运行 mira logout 清除后重新登录",
            )
        })
}

/// Checks the local credential only. No remote validation or device authentication.
pub fn has_session() -> io::Result<bool> {
    Ok(load(&entry()?)?.is_some())
}

fn remove(store: &Entry) -> io::Result<()> {
    match store.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(io::Error::other(VAULT)),
    }
}

/// Removes only Mira's local session. Does not revoke other clients' sessions.
pub fn logout() -> io::Result<()> {
    remove(&entry()?)?;
    cert::clear()
}

struct Reply {
    status: u16,
    body: Vec<u8>,
    token: Option<String>,
}

fn service_token(headers: &HeaderMap) -> Option<String> {
    headers.get_all("set-cookie").iter().find_map(|header| {
        let pair = header.to_str().ok()?.split(';').next()?.trim();
        let (name, value) = pair.split_once('=')?;
        (name == "serviceToken" && valid_cookie(value)).then(|| value.to_owned())
    })
}

fn agent_builder() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent("Mozilla/5.0 Mira")
}

fn agent() -> Agent {
    agent_builder().build().into()
}

// Keep raw HTTP errors, server messages and signed URLs out of CLI output.
fn request(client: &Agent, url: &str, sign: Option<&str>, timeout: Duration) -> io::Result<Reply> {
    let mut req = client.get(url).header("Cache-Control", "no-cache");
    if url == START {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string();
        req = req.query("_dc", &now_ms).header("Pragma", "no-cache");
    }
    if let Some(value) = sign {
        req = req.query("clientSign", value);
    }
    let mut response = req
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|e| match e {
            ureq::Error::Timeout(_) => {
                io::Error::new(io::ErrorKind::TimedOut, "小米账号服务请求超时")
            }
            _ => io::Error::other("无法连接小米账号服务，请检查网络及系统证书"),
        })?;
    let status = response.status().as_u16();
    let token = service_token(response.headers());
    let body = if status == 200 && sign.is_none() {
        response
            .body_mut()
            .with_config()
            .limit(256 * 1024)
            .read_to_vec()
            .map_err(|_| io::Error::other("读取账号服务响应失败"))?
    } else {
        Vec::new()
    };
    Ok(Reply {
        status,
        body,
        token,
    })
}

fn checked_url(raw: &str, sts: bool) -> io::Result<&str> {
    let invalid = || io::Error::other("拒绝非预期的小米授权地址");
    let uri = raw.parse::<Uri>().map_err(|_| invalid())?;
    let authority = uri.authority().ok_or_else(invalid)?.as_str();
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    let allowed = if sts {
        host == "sts-idm.api.io.mi.com" && uri.path() == "/sts"
    } else {
        host == "account.xiaomi.com" || host.ends_with(".account.xiaomi.com")
    };
    if !allowed
        || uri.scheme_str() != Some("https")
        || raw.contains(['#', '\\'])
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    {
        return Err(invalid());
    }
    Ok(raw)
}

fn field<'a>(data: &'a Value, name: &str) -> io::Result<&'a str> {
    data[name]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| io::Error::other(INVALID))
}

fn decimal(value: &Value) -> io::Result<String> {
    if let Some(n) = value.as_u64() {
        return Ok(n.to_string());
    }
    value
        .as_str()
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other(INVALID))
}

fn decode(reply: &Reply) -> io::Result<(i64, Value)> {
    if reply.status != 200 {
        return Err(io::Error::other(format!(
            "小米账号服务返回 HTTP {}",
            reply.status
        )));
    }
    let bytes = reply
        .body
        .strip_prefix(b"&&&START&&&")
        .unwrap_or(&reply.body);
    let value: Value = serde_json::from_slice(bytes).map_err(|_| io::Error::other(INVALID))?;
    let code = value["code"]
        .as_i64()
        .ok_or_else(|| io::Error::other(INVALID))?;
    Ok((code, value))
}

struct Challenge {
    login: String,
    poll: String,
    lifetime: Duration,
}

impl Drop for Challenge {
    fn drop(&mut self) {
        self.login.zeroize();
        self.poll.zeroize();
    }
}

fn challenge(reply: &Reply) -> io::Result<Challenge> {
    let (code, data) = decode(reply)?;
    if code != 0 {
        return Err(io::Error::other(format!("获取二维码失败，服务代码 {code}")));
    }
    let seconds = data["timeout"].as_f64().unwrap_or(300.).clamp(1., 300.);
    Ok(Challenge {
        login: checked_url(field(&data, "loginUrl")?, false)?.into(),
        poll: checked_url(field(&data, "lp")?, false)?.into(),
        lifetime: Duration::from_secs_f64(seconds),
    })
}

type Get<'a> = dyn FnMut(&str, Option<&str>, Duration) -> io::Result<Reply> + 'a;

fn redeem(data: &Value, get: &mut Get<'_>) -> io::Result<Session> {
    let endpoint = checked_url(field(data, "location")?, true)?;
    let secret = field(data, "ssecurity")?;
    let nonce = decimal(&data["nonce"])?;
    let user_id = decimal(&data["userId"])?;
    let cookie = field(data, "cUserId")?;
    if !valid_cookie(cookie) || STANDARD.decode(secret).is_err() {
        return Err(io::Error::other(INVALID));
    }
    let digest = Sha1::new()
        .chain_update(b"nonce=")
        .chain_update(nonce)
        .chain_update(b"&")
        .chain_update(secret)
        .finalize();
    let signature = STANDARD.encode(digest);
    match get(endpoint, Some(&signature), REQUEST_LIMIT)? {
        Reply {
            status: 200,
            token: Some(token),
            ..
        } if valid_cookie(&token) => Ok(Session {
            sid: "miconnect".into(),
            user_id,
            c_user_id: cookie.into(),
            ssecurity: secret.into(),
            service_token: token,
        }),
        _ => Err(io::Error::other("未获得小米互联会话，请重新扫码授权")),
    }
}

fn check_cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, "已取消登录"))
    } else {
        Ok(())
    }
}

fn sleep_cancelable(duration: Duration, cancel: &AtomicBool) -> io::Result<()> {
    let until = Instant::now() + duration;
    loop {
        check_cancelled(cancel)?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        thread::sleep(remaining.min(Duration::from_millis(100)));
    }
}

const DEFAULT_POLL_SLICE: Duration = Duration::from_secs(50);
#[cfg(test)]
const CANCELABLE_POLL_SLICE: Duration = Duration::from_secs(3);
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const PRECONNECT_HEAD_START: Duration = Duration::from_millis(300);
const MIN_IMMEDIATE_REPOLL_ELAPSED: Duration = Duration::from_secs(2);

fn poll_login(reply: io::Result<Reply>, cancel: &AtomicBool) -> io::Result<Option<Value>> {
    match &reply {
        Err(error) if error.kind() == io::ErrorKind::TimedOut => return Ok(None),
        Ok(Reply {
            status: 204 | 408 | 504,
            ..
        }) => return Ok(None),
        _ => check_cancelled(cancel)?,
    }
    let (code, data) = decode(&reply?)?;
    Ok((code == 0).then_some(data))
}

fn poll_backoff(reply: &io::Result<Reply>, elapsed: Duration) -> Duration {
    if elapsed >= MIN_IMMEDIATE_REPOLL_ELAPSED
        && matches!(
            reply,
            Err(error) if error.kind() == io::ErrorKind::TimedOut
        )
        || (elapsed >= MIN_IMMEDIATE_REPOLL_ELAPSED
            && matches!(
                reply,
                Ok(Reply {
                    status: 204 | 408 | 504,
                    ..
                })
            ))
    {
        Duration::ZERO
    } else {
        Duration::from_secs(1)
    }
}

fn spawn_request(
    client: &Agent,
    url: &str,
    sign: Option<&str>,
    timeout: Duration,
) -> io::Result<mpsc::Receiver<io::Result<Reply>>> {
    let client = client.clone();
    let url = Zeroizing::new(url.to_owned());
    let sign = sign.map(|value| Zeroizing::new(value.to_owned()));
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("mira-account-http".into())
        .spawn(move || {
            let result = request(&client, &url, sign.as_deref().map(String::as_str), timeout);
            let _ = tx.send(result);
        })
        .map_err(|_| io::Error::other("无法启动账号网络请求线程"))?;
    Ok(rx)
}

fn recv_cancelable(
    rx: &mpsc::Receiver<io::Result<Reply>>,
    cancel: &AtomicBool,
) -> io::Result<Reply> {
    loop {
        check_cancelled(cancel)?;
        match rx.recv_timeout(CANCEL_CHECK_INTERVAL) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("小米账号服务请求意外中断"));
            }
        }
    }
}

fn recv_brief(
    rx: &mpsc::Receiver<io::Result<Reply>>,
    wait: Duration,
    cancel: &AtomicBool,
) -> io::Result<Option<io::Result<Reply>>> {
    let until = Instant::now() + wait;
    loop {
        check_cancelled(cancel)?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(result) => return Ok(Some(result)),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Ok(Some(Err(io::Error::other("小米账号服务请求意外中断"))));
            }
        }
    }
}

fn sign_in(
    store: &Entry,
    wait: Duration,
    poll_slice: Duration,
    cancel: &AtomicBool,
    show: impl FnOnce(&str, Duration) -> io::Result<()>,
    get: &mut Get<'_>,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    let qr = challenge(&get(START, None, REQUEST_LIMIT)?)?;
    check_cancelled(cancel)?;
    let lifetime = qr.lifetime.min(wait);
    let end = Instant::now() + lifetime;
    show(&qr.login, lifetime)?;
    let remaining = || end.saturating_duration_since(Instant::now());
    let authorization = loop {
        check_cancelled(cancel)?;
        let budget = remaining();
        if budget.is_zero() {
            return Err(io::Error::other(EXPIRED));
        }
        let poll_started = Instant::now();
        let result = get(&qr.poll, None, poll_slice.min(budget));
        let backoff = poll_backoff(&result, poll_started.elapsed());
        if let Some(data) = poll_login(result, cancel)? {
            break data;
        }
        if !backoff.is_zero() {
            sleep_cancelable(remaining().min(backoff), cancel)?;
        }
    };
    if remaining().is_zero() {
        return Err(io::Error::other(EXPIRED));
    }
    let session = redeem(&authorization, get)?;
    check_cancelled(cancel)?;
    let encoded = serde_json::to_vec(&session).map_err(|_| io::Error::other(INVALID))?;
    store
        .set_secret(&Zeroizing::new(encoded))
        .map_err(|_| io::Error::other(VAULT))
}

type SpawnGet<'a> =
    dyn FnMut(&str, Option<&str>, Duration) -> io::Result<mpsc::Receiver<io::Result<Reply>>> + 'a;

/// Cancelable QR sign-in that holds full-length long-poll requests open (avoiding short
/// disconnect/reconnect churn) and starts the initial long-poll slightly before displaying the QR
/// so cold DNS/TLS handshakes do not race against an immediate phone scan.
fn sign_in_cancelable(
    store: &Entry,
    wait: Duration,
    poll_slice: Duration,
    head_start: Duration,
    cancel: &AtomicBool,
    show: impl FnOnce(&str, Duration) -> io::Result<()>,
    spawn_get: &mut SpawnGet<'_>,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    let start_rx = spawn_get(START, None, REQUEST_LIMIT)?;
    let qr = challenge(&recv_cancelable(&start_rx, cancel)?)?;
    check_cancelled(cancel)?;

    let lifetime = qr.lifetime.min(wait);
    let end = Instant::now() + lifetime;
    let remaining = || end.saturating_duration_since(Instant::now());

    // Begin attaching to the long-polling endpoint before displaying the QR code so that on cold
    // starts the server-side listener is already active when the user scans immediately.
    let initial_started = Instant::now();
    let mut initial_rx = Some(spawn_get(&qr.poll, None, poll_slice.min(lifetime))?);
    let mut early_result = None;
    if !head_start.is_zero()
        && let Some(rx) = initial_rx.as_ref()
        && let Some(result) = recv_brief(rx, head_start.min(lifetime), cancel)?
    {
        initial_rx = None;
        early_result = Some(result);
    }

    let mut authorization = None;
    let mut pending_backoff = Duration::ZERO;
    if let Some(result) = early_result {
        pending_backoff = poll_backoff(&result, initial_started.elapsed());
        if let Some(data) = poll_login(result, cancel)? {
            authorization = Some(data);
        }
    }

    if authorization.is_none() {
        check_cancelled(cancel)?;
        let left = remaining();
        if left.is_zero() {
            return Err(io::Error::other(EXPIRED));
        }
        show(&qr.login, left)?;
    }

    let authorization = match authorization {
        Some(data) => data,
        None => loop {
            check_cancelled(cancel)?;
            if !pending_backoff.is_zero() {
                let wait_for = remaining().min(pending_backoff);
                pending_backoff = Duration::ZERO;
                sleep_cancelable(wait_for, cancel)?;
            }
            let budget = remaining();
            if budget.is_zero() {
                return Err(io::Error::other(EXPIRED));
            }
            let (rx, poll_started) = match initial_rx.take() {
                Some(rx) => (rx, initial_started),
                None => (
                    spawn_get(&qr.poll, None, poll_slice.min(budget))?,
                    Instant::now(),
                ),
            };
            let result = recv_cancelable(&rx, cancel);
            let backoff = poll_backoff(&result, poll_started.elapsed());
            if let Some(data) = poll_login(result, cancel)? {
                break data;
            }
            if !backoff.is_zero() {
                sleep_cancelable(remaining().min(backoff), cancel)?;
            }
        },
    };

    if remaining().is_zero() {
        return Err(io::Error::other(EXPIRED));
    }
    let session = redeem(&authorization, &mut |url, sign, limit| {
        let rx = spawn_get(url, sign, limit)?;
        recv_cancelable(&rx, cancel)
    })?;
    check_cancelled(cancel)?;
    let encoded = serde_json::to_vec(&session).map_err(|_| io::Error::other(INVALID))?;
    store
        .set_secret(&Zeroizing::new(encoded))
        .map_err(|_| io::Error::other(VAULT))
}

/// Start QR sign-in. The link passed to `show` is sensitive. Display it only
/// in a trusted UI for the person signing in and keep it out of logs.
pub fn login(
    timeout: Option<Duration>,
    show: impl FnOnce(&str, Duration) -> io::Result<()>,
) -> io::Result<()> {
    let client = agent();
    sign_in(
        &entry()?,
        timeout.unwrap_or(MAX_AGE),
        DEFAULT_POLL_SLICE,
        &AtomicBool::new(false),
        show,
        &mut |url, sign, limit| request(&client, url, sign, limit),
    )
}

/// Like [`login`], but holds full-length long-poll requests open on a helper thread so
/// cancellation aborts promptly without chopping long-polling into 3-second disconnects.
pub fn login_cancelable(
    timeout: Option<Duration>,
    cancel: &AtomicBool,
    show: impl FnOnce(&str, Duration) -> io::Result<()>,
) -> io::Result<()> {
    let client = agent();
    sign_in_cancelable(
        &entry()?,
        timeout.unwrap_or(MAX_AGE),
        DEFAULT_POLL_SLICE,
        PRECONNECT_HEAD_START,
        cancel,
        show,
        &mut |url, sign, limit| spawn_request(&client, url, sign, limit),
    )
}
