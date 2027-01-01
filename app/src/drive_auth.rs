#![allow(dead_code)]
//! Google Drive Desktop OAuth 2.0 (PKCE + loopback 127.0.0.1) and OS keyring token storage.
//!
//! Security invariants:
//! - Requests only `https://www.googleapis.com/auth/drive.file` (never full-Drive `drive` scope).
//! - Refresh tokens are stored in the OS credential store (`keyring`) — never in JSON files or logs.
//! - `OAuthTokens` and `PkceChallenge` redact secrets in `Debug`.

use std::collections::HashMap;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const DRIVE_FILE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_REVOKE_ENDPOINT: &str = "https://oauth2.googleapis.com/revoke";
const KEYRING_SERVICE: &str = "slotone.google_drive";

#[derive(Clone)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl fmt::Debug for PkceChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PkceChallenge")
            .field("verifier", &"<redacted>")
            .field("challenge", &self.challenge)
            .field("state", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: u64,
    #[serde(default)]
    pub scope: Option<String>,
}

impl fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokens")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish()
    }
}

pub fn generate_pkce() -> Result<PkceChallenge, String> {
    let mut verifier_bytes = [0u8; 32];
    getrandom::getrandom(&mut verifier_bytes).map_err(|e| format!("RNG error: {e}"))?;
    let mut state_bytes = [0u8; 16];
    getrandom::getrandom(&mut state_bytes).map_err(|e| format!("RNG error: {e}"))?;

    let verifier = base64url_no_pad(&verifier_bytes);
    let challenge = pkce_s256_challenge(&verifier);
    let state = base64url_no_pad(&state_bytes);
    Ok(PkceChallenge {
        verifier,
        challenge,
        state,
    })
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_no_pad(&digest)
}

pub fn build_authorize_url(client_id: &str, redirect_uri: &str, pkce: &PkceChallenge) -> String {
    format!(
        "{GOOGLE_AUTH_ENDPOINT}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={}&code_challenge_method=S256&state={}&access_type=offline&prompt=consent",
        pct_encode(client_id),
        pct_encode(redirect_uri),
        pct_encode(DRIVE_FILE_SCOPE),
        pct_encode(&pkce.challenge),
        pct_encode(&pkce.state),
    )
}

pub struct LoopbackOAuthListener {
    listener: TcpListener,
    pub redirect_uri: String,
}

impl LoopbackOAuthListener {
    pub fn bind() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to bind 127.0.0.1 loopback port: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("Failed to read loopback address: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set loopback nonblocking: {e}"))?;
        Ok(Self {
            listener,
            redirect_uri: format!("http://127.0.0.1:{}/callback", addr.port()),
        })
    }

    pub fn wait_for_code(&self, expected_state: &str, timeout: Duration) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut reader = BufReader::new(
                        stream
                            .try_clone()
                            .map_err(|e| format!("Loopback clone error: {e}"))?,
                    );
                    let mut request_line = String::new();
                    reader
                        .read_line(&mut request_line)
                        .map_err(|e| format!("Failed to read OAuth callback: {e}"))?;

                    let target = request_line.split_whitespace().nth(1).unwrap_or("");
                    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
                    let params = parse_query(query);

                    if let Some(err) = params.get("error") {
                        let _ = write_http_response(
                            &mut stream,
                            400,
                            "SlotOne Google Drive authorization was cancelled or denied. You can close this tab.",
                        );
                        return Err(format!("Google OAuth error: {err}"));
                    }

                    let state = params.get("state").map(String::as_str).unwrap_or("");
                    if state != expected_state {
                        let _ = write_http_response(
                            &mut stream,
                            400,
                            "OAuth state mismatch. Please retry from SlotOne.",
                        );
                        return Err("OAuth state mismatch (CSRF check failed)".into());
                    }

                    let code = params
                        .get("code")
                        .filter(|c| !c.is_empty())
                        .cloned()
                        .ok_or_else(|| {
                            let _ = write_http_response(
                                &mut stream,
                                400,
                                "Missing authorization code. Please retry from SlotOne.",
                            );
                            "Missing OAuth authorization code".to_string()
                        })?;

                    let _ = write_http_response(
                        &mut stream,
                        200,
                        "SlotOne is now connected to Google Drive. You can close this tab and return to the app.",
                    );
                    return Ok(code);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err("Timed out waiting for Google sign-in in browser".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(format!("Loopback accept error: {e}")),
            }
        }
    }
}

pub trait TokenStore: Send + Sync {
    fn save_refresh_token(&self, account: &str, token: &str) -> Result<(), String>;
    fn load_refresh_token(&self, account: &str) -> Result<Option<String>, String>;
    fn delete_refresh_token(&self, account: &str) -> Result<(), String>;
}

pub struct KeyringTokenStore;

impl TokenStore for KeyringTokenStore {
    fn save_refresh_token(&self, account: &str, token: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, account)
            .map_err(|e| format!("Keyring entry error: {e}"))?;
        entry
            .set_password(token)
            .map_err(|e| format!("Failed to save refresh token to OS credential store: {e}"))
    }

    fn load_refresh_token(&self, account: &str) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, account)
            .map_err(|e| format!("Keyring entry error: {e}"))?;
        match entry.get_password() {
            Ok(pw) => Ok(Some(pw)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!(
                "Failed to read refresh token from OS credential store: {e}"
            )),
        }
    }

    fn delete_refresh_token(&self, account: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, account)
            .map_err(|e| format!("Keyring entry error: {e}"))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!(
                "Failed to remove refresh token from OS credential store: {e}"
            )),
        }
    }
}

#[derive(Default)]
pub struct MemoryTokenStore {
    tokens: Mutex<HashMap<String, String>>,
}

impl TokenStore for MemoryTokenStore {
    fn save_refresh_token(&self, account: &str, token: &str) -> Result<(), String> {
        self.tokens
            .lock()
            .unwrap()
            .insert(account.to_string(), token.to_string());
        Ok(())
    }

    fn load_refresh_token(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.tokens.lock().unwrap().get(account).cloned())
    }

    fn delete_refresh_token(&self, account: &str) -> Result<(), String> {
        self.tokens.lock().unwrap().remove(account);
        Ok(())
    }
}

pub fn exchange_code_for_tokens(
    client_id: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<OAuthTokens, String> {
    let body = format!(
        "client_id={}&code={}&code_verifier={}&grant_type=authorization_code&redirect_uri={}",
        pct_encode(client_id),
        pct_encode(code),
        pct_encode(code_verifier),
        pct_encode(redirect_uri),
    );
    post_token_form(&body)
}

pub fn refresh_access_token(client_id: &str, refresh_token: &str) -> Result<OAuthTokens, String> {
    let body = format!(
        "client_id={}&refresh_token={}&grant_type=refresh_token",
        pct_encode(client_id),
        pct_encode(refresh_token),
    );
    post_token_form(&body)
}

pub fn revoke_token(token: &str) -> Result<(), String> {
    let body = format!("token={}", pct_encode(token));
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build();
    let resp = agent
        .post(GOOGLE_REVOKE_ENDPOINT)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&body);
    match resp {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(400, _)) => Ok(()), // already revoked/expired
        Err(e) => Err(format!("Google token revocation failed: {e}")),
    }
}

fn post_token_form(form_body: &str) -> Result<OAuthTokens, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build();
    let resp = agent
        .post(GOOGLE_TOKEN_ENDPOINT)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(form_body)
        .map_err(|e| format!("Google OAuth token request failed: {e}"))?;
    resp.into_json::<OAuthTokens>()
        .map_err(|e| format!("Invalid Google OAuth token JSON: {e}"))
}

fn write_http_response(
    stream: &mut std::net::TcpStream,
    status: u16,
    message: &str,
) -> Result<(), String> {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let body = format!(
        "<!doctype html><html><body style='font-family:system-ui;padding:2rem;background:#1a0c0e;color:#f5ecec'><h2>SlotOne</h2><p>{message}</p></body></html>"
    );
    let raw = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(raw.as_bytes())
        .map_err(|e| format!("HTTP response write error: {e}"))?;
    let _ = stream.flush();
    Ok(())
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            out.insert(pct_decode(k), pct_decode(v));
        }
    }
    out
}

fn pct_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn base64url_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpStream;

    #[test]
    fn pkce_challenge_matches_rfc7636_s256_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);

        let pkce = generate_pkce().unwrap();
        assert_eq!(pkce.challenge, pkce_s256_challenge(&pkce.verifier));
        assert!(!pkce.verifier.contains('='));
    }

    #[test]
    fn authorize_url_uses_drive_file_scope_only_and_loopback_redirect() {
        let pkce = PkceChallenge {
            verifier: "v".into(),
            challenge: "c".into(),
            state: "s".into(),
        };
        let url = build_authorize_url(
            "client-123.apps.googleusercontent.com",
            "http://127.0.0.1:4321/callback",
            &pkce,
        );
        assert!(url.contains("scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fdrive.file"));
        assert!(!url.contains("auth%2Fdrive&"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A4321%2Fcallback"));
    }

    #[test]
    fn loopback_listener_accepts_matching_state_and_rejects_csrf_mismatch() {
        let listener = LoopbackOAuthListener::bind().unwrap();
        let addr = listener
            .redirect_uri
            .trim_start_matches("http://")
            .trim_end_matches("/callback")
            .to_string();

        // 1. CSRF state mismatch is rejected
        let addr_clone = addr.clone();
        std::thread::spawn(move || {
            let mut stream = TcpStream::connect(&addr_clone).unwrap();
            stream
                .write_all(
                    b"GET /callback?code=abc&state=wrong HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                .unwrap();
        });
        let err = listener
            .wait_for_code("expected-state", Duration::from_secs(2))
            .unwrap_err();
        assert!(err.contains("state mismatch"));

        // 2. Matching state succeeds
        let listener2 = LoopbackOAuthListener::bind().unwrap();
        let addr2 = listener2
            .redirect_uri
            .trim_start_matches("http://")
            .trim_end_matches("/callback")
            .to_string();
        std::thread::spawn(move || {
            let mut stream = TcpStream::connect(&addr2).unwrap();
            stream
                .write_all(b"GET /callback?code=auth-code-xyz&state=good-state HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .unwrap();
        });
        let code = listener2
            .wait_for_code("good-state", Duration::from_secs(2))
            .unwrap();
        assert_eq!(code, "auth-code-xyz");
    }

    #[test]
    fn token_debug_redacts_secrets_and_memory_store_roundtrips() {
        let tokens = OAuthTokens {
            access_token: "ya29.super-secret".into(),
            refresh_token: Some("1//0g-refresh-secret".into()),
            expires_in: 3600,
            scope: Some(DRIVE_FILE_SCOPE.into()),
        };
        let dbg = format!("{tokens:?}");
        assert!(!dbg.contains("ya29.super-secret"));
        assert!(!dbg.contains("1//0g-refresh-secret"));

        let store = MemoryTokenStore::default();
        assert_eq!(store.load_refresh_token("default").unwrap(), None);
        store.save_refresh_token("default", "refresh-123").unwrap();
        assert_eq!(
            store.load_refresh_token("default").unwrap().as_deref(),
            Some("refresh-123")
        );
        store.delete_refresh_token("default").unwrap();
        assert_eq!(store.load_refresh_token("default").unwrap(), None);
    }
}
