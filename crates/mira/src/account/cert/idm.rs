//! Encrypted Xiaomi IDM certificate requests.
use super::{Session, invalid};
use crate::account::{agent, field};
use crate::random;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use sha2::{Digest, Sha256};
use std::{
    io,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use x509_cert::{Certificate, der::DecodePem};
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
pub(super) enum Endpoint {
    Account,
    Device,
}

impl Endpoint {
    fn path(self) -> &'static str {
        match self {
            Self::Account => "/appgateway/miot/miconnect_server/MiconnectService/common/lv2Cert",
            Self::Device => {
                "/appgateway/miot/miconnect_server/MiconnectService/common/lyra/getCert"
            }
        }
    }
}

// The only reserved characters in the two base64 alphabets used below.
fn form_value(s: &str) -> String {
    let mut escaped = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '+' => escaped.push_str("%2B"),
            '/' => escaped.push_str("%2F"),
            '=' => escaped.push_str("%3D"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn signed_form(
    endpoint: Endpoint,
    plaintext: &[u8],
    security: &[u8],
    nonce: &[u8; 12],
    salt: &str,
    iv: &[u8; 12],
) -> io::Result<(String, Aes256Gcm)> {
    let mut digest = Sha256::new();
    digest.update(security);
    digest.update(nonce);
    let secret = Zeroizing::new(<[u8; 32]>::from(digest.finalize()));
    let cipher = Aes256Gcm::new_from_slice(&secret[..]).map_err(|_| invalid())?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(iv), plaintext)
        .map_err(|_| invalid())?;
    let encoded = STANDARD.encode([iv.as_slice(), &ciphertext].concat());
    // The service signs unescaped fields. Encode form values only after signing.
    let key_text = Zeroizing::new(STANDARD.encode(&secret[..]));
    let mut signature = Sha256::new();
    for piece in [
        "POST&",
        endpoint.path(),
        "&data=",
        &encoded,
        "&rc4_hash__=",
        salt,
        "&",
        key_text.as_str(),
    ] {
        signature.update(piece);
    }
    let fields = [
        ("_nonce", form_value(&STANDARD.encode(nonce))),
        ("data", form_value(&encoded)),
        ("rc4_hash__", salt.to_owned()),
        (
            "signature",
            form_value(&STANDARD.encode(signature.finalize())),
        ),
    ];
    let form = fields
        .map(|(name, value)| format!("{name}={value}"))
        .join("&");
    Ok((form, cipher))
}

fn parse_response(cipher: &Aes256Gcm, body: &[u8]) -> io::Result<Certificate> {
    let input = body.trim_ascii();
    let clear = match input {
        [b'{', ..] => std::borrow::Cow::Borrowed(input),
        _ if input.starts_with(b"&&&START&&&") => std::borrow::Cow::Borrowed(input),
        _ => {
            let sealed = STANDARD.decode(input).map_err(|_| invalid())?;
            let (iv, body) = sealed
                .split_first_chunk::<12>()
                .filter(|(_, body)| body.len() >= 16)
                .ok_or_else(invalid)?;
            std::borrow::Cow::Owned(
                cipher
                    .decrypt(Nonce::from_slice(iv), body)
                    .map_err(|_| io::Error::other("证书响应完整性校验失败"))?,
            )
        }
    };
    let json = clear.strip_prefix(b"&&&START&&&").unwrap_or(&clear);
    let data: serde_json::Value = serde_json::from_slice(json).map_err(|_| invalid())?;
    let code = data["code"].as_i64().ok_or_else(invalid)?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "小米证书服务返回代码 {code}，请检查系统时间和登录状态"
        )));
    }
    Certificate::from_pem(field(&data["result"], "cert")?.as_bytes()).map_err(|_| invalid())
}

pub(super) fn fetch(
    session: &Session,
    endpoint: Endpoint,
    payload: &[u8],
) -> io::Result<Certificate> {
    let minutes = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs()
        / 60;
    let mut nonce = random::<12>()?;
    nonce[8..].copy_from_slice(&(minutes as u32).to_be_bytes());
    let security = Zeroizing::new(STANDARD.decode(&session.ssecurity).map_err(|_| invalid())?);
    let (body, cipher) = signed_form(
        endpoint,
        payload,
        &security,
        &nonce,
        &URL_SAFE_NO_PAD.encode(random::<8>()?),
        &random()?,
    )?;
    let cookie = Zeroizing::new(format!(
        "serviceToken={}; cUserId={}",
        session.service_token, session.c_user_id
    ));
    let mut header = ureq::http::HeaderValue::from_str(&cookie).map_err(|_| invalid())?;
    header.set_sensitive(true);
    let url = format!("https://idm.api.io.mi.com/app{}", endpoint.path());
    // Preserve the gateway's spelling of PROTOCAL.
    let mut request = agent().post(url);
    for (name, value) in [
        ("User-Agent", "IDM"),
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("X-XIAOMI-PROTOCAL-FLAG", "PROTOCAL-HTTPS"),
        ("MIOT-ENCRYPT-ALGORITHM", "ENCRYPT-AES"),
        ("SHA-ALGORITHM", "HASH-SHA256"),
    ] {
        request = request.header(name, value);
    }
    let mut response = request
        .header("Cookie", header)
        .config()
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .send(body.as_bytes())
        .map_err(|_| io::Error::other("小米证书服务请求失败，请检查网络或系统证书"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(io::Error::other(match status {
            401 | 403 => format!("小米证书服务拒绝授权（HTTP {status}），请重新运行 mira login"),
            _ => format!("小米证书服务返回 HTTP {status}"),
        }));
    }
    let raw = response
        .body_mut()
        .with_config()
        .limit(128 * 1024)
        .read_to_vec()
        .map_err(|_| invalid())?;
    parse_response(&cipher, &raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_form_matches_independent_fixture() {
        // Node AES-256-GCM + URLSearchParams, SHA-256 over the complete form.
        for (endpoint, expected) in [
            (
                Endpoint::Account,
                "3sHHu+mlUXxMTUuynPW8sXPUQ42wJ8YDLAVN1sMuIQg=",
            ),
            (
                Endpoint::Device,
                "QsCg7H4P+8WMwfBJlMT+qz3CsU8iqgrmw2r4E4AqV4o=",
            ),
        ] {
            let (body, _) = signed_form(
                endpoint,
                b"sample request",
                b"mira-fixture-v2",
                &[37; 12],
                "bWlyYQ",
                &[91; 12],
            )
            .unwrap();
            assert_eq!(STANDARD.encode(Sha256::digest(body)), expected);
        }
    }

    #[test]
    fn response_integrity_and_redaction() {
        let cipher = Aes256Gcm::new_from_slice(&[4; 32]).unwrap();
        let plain = br#"&&&START&&&{"code":42,"message":"private-detail"}"#;
        let mut bytes = vec![3; 12];
        let sealed = cipher
            .encrypt(Nonce::from_slice(&bytes), plain.as_slice())
            .unwrap();
        bytes.extend(sealed);
        let encoded = STANDARD.encode(&bytes);
        for body in [plain.as_slice(), encoded.as_bytes()] {
            let err = parse_response(&cipher, body).unwrap_err().to_string();
            assert!(err.contains("42") && !err.contains("private-detail"));
        }
        bytes[12] ^= 1;
        let err = parse_response(&cipher, STANDARD.encode(bytes).as_bytes()).unwrap_err();
        assert!(err.to_string().contains("完整性"));
    }
}
