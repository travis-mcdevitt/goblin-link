//! The Muse device API client: leased-VM lookup and device-token rotation.
//!
//! Port of `muse_api.py`. Two calls over HTTPS:
//!
//! * [`fetch_vms`] — `GET /fetch_vms` with the device access token as a bearer,
//!   returning the leased VMs and a fresh per-VM bearer for each.
//! * [`refresh_device_token`] — `POST /device_token/refresh` with the refresh
//!   token, rotating the token pair.
//!
//! Two reference rules are preserved exactly, because breaking either silently
//! bricks a pairing:
//!
//! * The access token is **never** presented to the refresh endpoint. The
//!   server can accept it and return 200 with replacement tokens that every
//!   other endpoint then rejects, overwriting working credentials.
//! * Apps now hand over refresh tokens already carrying a `hatch_refresh:`
//!   prefix; we take only the part after the last `:` and add the prefix
//!   ourselves, since doubling it makes the server reject it.

use std::fmt;
use std::time::Duration;

use serde_json::Value;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::error::ApiError;
use crate::http::{self, HttpHeader};
use crate::tls;

/// Default device API base.
pub const API_BASE: &str = "https://api.muse.ai";
const FETCH_PATH: &str = "/fetch_vms";
const REFRESH_PATH: &str = "/device_token/refresh";
const WAKE_PATH: &str = "/vm/wake";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const WAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The URL that API paths are appended to: `api_url_v2`, or the Muse API.
pub fn api_root(api_url_v2: &str) -> String {
    let root = if api_url_v2.is_empty() {
        API_BASE
    } else {
        api_url_v2
    };
    root.trim_end_matches('/').to_owned()
}

/// The `User-Agent` for every request: the device model (when
/// readable), the OS/arch, and the crate marker.
pub fn user_agent() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let mut details: Vec<String> = Vec::new();
    if let Ok(model) = std::fs::read_to_string("/proc/device-tree/model") {
        let model = model.replace('\0', "");
        let model = model.trim();
        if !model.is_empty() {
            details.push(model.to_owned());
        }
    }
    details.push(format!(
        "{} {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    let joined = details.join("; ");
    format!("musegadget/{version} ({joined}) goblin-link-rs/{version}")
}

/// A leased VM the device can connect to.
#[derive(Clone, PartialEq, Eq)]
pub struct Vm {
    /// WebSocket URL or host of the VM.
    pub vm_url: String,
    /// Per-VM bearer token for the Noise upgrade (secret).
    pub vm_auth_token: String,
    /// Human-readable VM name.
    pub vm_name: String,
    /// VM identifier.
    pub vm_id: String,
    /// Whether this is the device's default VM.
    pub is_default: bool,
}

impl fmt::Debug for Vm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vm")
            .field("vm_url", &self.vm_url)
            .field("vm_auth_token", &"<redacted>")
            .field("vm_name", &self.vm_name)
            .field("vm_id", &self.vm_id)
            .field("is_default", &self.is_default)
            .finish()
    }
}

/// A rotated device-token pair.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    /// New device access token (secret).
    pub access_token: String,
    /// New refresh token (secret).
    pub refresh_token: String,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Tokens(<redacted>)")
    }
}

struct Endpoint {
    host: String,
    port: u16,
    base_path: String,
}

fn parse_root(root: &str) -> Result<Endpoint, ApiError> {
    let (scheme, rest) = root
        .split_once("://")
        .ok_or_else(|| ApiError::Request("API root has no scheme".into()))?;
    if scheme != "https" {
        return Err(ApiError::Request("API root must be https".into()));
    }
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_owned(),
            p.parse::<u16>()
                .map_err(|_| ApiError::Request("API root has a bad port".into()))?,
        ),
        None => (authority.to_owned(), 443),
    };
    if host.is_empty() {
        return Err(ApiError::Request("API root has no host".into()));
    }
    Ok(Endpoint {
        host,
        port,
        base_path: path.trim_end_matches('/').to_owned(),
    })
}

async fn connect_tls(
    endpoint: &Endpoint,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, ApiError> {
    let tcp = TcpStream::connect((endpoint.host.as_str(), endpoint.port))
        .await
        .map_err(|e| ApiError::Transport(e.to_string()))?;
    let connector = TlsConnector::from(tls::client_config());
    let server_name = rustls_pki_types::ServerName::try_from(endpoint.host.clone())
        .map_err(|_| ApiError::Request("API root host is not a valid DNS name".into()))?;
    connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| ApiError::Transport(e.to_string()))
}

/// Looks up the leased VMs for `access_token`.
///
/// A 401 ([`ApiError::is_unauthorized`]) means the device token was rejected
/// and a retry will not help; a transport error ([`ApiError::is_transient`])
/// is worth retrying.
pub async fn fetch_vms(access_token: &str, root: &str) -> Result<Vec<Vm>, ApiError> {
    let endpoint = parse_root(root)?;
    let path = format!("{}{}", endpoint.base_path, FETCH_PATH);
    let ua = user_agent();
    let auth = format!("Bearer {access_token}");
    let headers = [
        HttpHeader {
            name: "Authorization",
            value: &auth,
        },
        HttpHeader {
            name: "X-API-Version",
            value: "1.0.0",
        },
        HttpHeader {
            name: "User-Agent",
            value: &ua,
        },
        HttpHeader {
            name: "Accept",
            value: "application/json",
        },
    ];

    let resp = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut stream = connect_tls(&endpoint).await?;
        http::request(&mut stream, &endpoint.host, "GET", &path, &headers, b"").await
    })
    .await
    .map_err(|_| ApiError::Transport("request timed out".into()))??;

    if resp.status == 401 {
        return Err(ApiError::Http(401));
    }
    if !(200..300).contains(&resp.status) {
        return Err(ApiError::Http(resp.status));
    }
    parse_vm_list(&resp.body)
}

fn parse_vm_list(body: &[u8]) -> Result<Vec<Vm>, ApiError> {
    let data: Value = serde_json::from_slice(body).map_err(|_| ApiError::BadResponse)?;
    let obj = data.as_object().ok_or(ApiError::BadResponse)?;
    if obj.get("error_title").is_some_and(|v| !v.is_null())
        || obj.get("backend_error_code").is_some_and(|v| !v.is_null())
    {
        return Err(ApiError::BadResponse);
    }
    let list = obj
        .get("vm_list")
        .and_then(Value::as_array)
        .ok_or(ApiError::BadResponse)?;
    let mut vms = Vec::new();
    for entry in list {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let vm_url = entry
            .get("vm_ws_url")
            .or_else(|| entry.get("vm_url"))
            .and_then(Value::as_str);
        let vm_token = entry.get("vm_auth_token").and_then(Value::as_str);
        if let (Some(url), Some(token)) = (vm_url, vm_token) {
            if url.is_empty() || token.is_empty() {
                continue;
            }
            vms.push(Vm {
                vm_url: url.to_owned(),
                vm_auth_token: token.to_owned(),
                vm_name: entry
                    .get("vm_name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                vm_id: entry
                    .get("vm_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                is_default: entry
                    .get("default")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        }
    }
    Ok(vms)
}

/// Rotates the device token pair with the refresh token.
///
/// Returns the new pair. A 401 means the pairing is gone and the device must
/// be paired again. `sdk_token`, when present, is sent so a token set after
/// pairing takes effect.
pub async fn refresh_device_token(
    refresh_token: &str,
    device_id: &str,
    root: &str,
    sdk_token: Option<&str>,
) -> Result<Tokens, ApiError> {
    let endpoint = parse_root(root)?;
    let path = format!("{}{}", endpoint.base_path, REFRESH_PATH);
    // Take only the part after the last ':' and add the prefix ourselves.
    let raw_refresh = refresh_token.rsplit(':').next().unwrap_or(refresh_token);
    let auth = format!("Bearer hatch_refresh:{raw_refresh}");
    let ua = user_agent();

    let mut body = serde_json::Map::new();
    body.insert("device_id".into(), Value::String(device_id.to_owned()));
    if let Some(token) = sdk_token {
        body.insert("sdk_token".into(), Value::String(token.to_owned()));
    }
    let body = serde_json::to_vec(&Value::Object(body)).map_err(|_| ApiError::BadResponse)?;

    let headers = [
        HttpHeader {
            name: "Authorization",
            value: &auth,
        },
        HttpHeader {
            name: "Content-Type",
            value: "application/json",
        },
        HttpHeader {
            name: "User-Agent",
            value: &ua,
        },
    ];

    let resp = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut stream = connect_tls(&endpoint).await?;
        http::request(&mut stream, &endpoint.host, "POST", &path, &headers, &body).await
    })
    .await
    .map_err(|_| ApiError::Transport("request timed out".into()))??;

    if !(200..300).contains(&resp.status) {
        return Err(ApiError::Http(resp.status));
    }
    parse_tokens(&resp.body)
}

/// What a VM wake heard back: the HTTP status (`None`: no response) and, on a 429 or a 503,
/// its `Retry-After`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakeAnswer {
    /// The HTTP status, or `None` when no response arrived.
    pub status: Option<u16>,
    /// `Retry-After` (delta-seconds, capped at a day), kept only for a 429 or a 503.
    pub retry_after: Option<Duration>,
}

/// The longest `Retry-After` taken.
const RETRY_AFTER_MAX_S: u64 = 86_400;

/// A `Retry-After` in delta-seconds. The HTTP-date form, or anything else, is no hint.
fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    let value = value?.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Digits only, so a parse failure is an overflow: that is "very long".
    let secs = value.parse::<u64>().unwrap_or(RETRY_AFTER_MAX_S);
    Some(Duration::from_secs(secs.min(RETRY_AFTER_MAX_S)))
}

/// The id a session names for this VM: its `vm_id`, else the first host label of its URL
/// (`wss://<id>.<domain>/`, letters, digits and dashes only). A VM's name is never an id.
/// `None`: nothing to wake it by.
pub fn wake_vm_id(vm: &Vm) -> Option<String> {
    if !vm.vm_id.is_empty() {
        return Some(vm.vm_id.clone());
    }
    let host = vm.vm_url.split_once("://")?.1;
    let (label, _) = host.split_once('.')?;
    let label_ok = !label.is_empty()
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    label_ok.then(|| label.to_owned())
}

/// A random number in `[0, 1)` for spreading out waits, so devices that lost their VMs together
/// do not all ask in step.
pub fn wake_jitter() -> f64 {
    use rand_core::{OsRng, RngCore};
    f64::from(OsRng.next_u32()) / (f64::from(u32::MAX) + 1.0)
}

/// Asks the Muse API to start a suspended VM, as the Muse app does before it connects.
///
/// Never fails: `status` is `None` when no response arrived (200 also answers for a VM that is
/// already up). No answer says anything about the device token; only [`fetch_vms`] decides that.
/// The token goes to `root` only, and into no log line.
pub async fn wake_vm(access_token: &str, vm_id: &str, root: &str) -> WakeAnswer {
    let none = WakeAnswer {
        status: None,
        retry_after: None,
    };
    let Ok(endpoint) = parse_root(root) else {
        return none;
    };
    let path = format!("{}{}", endpoint.base_path, WAKE_PATH);
    let sent = tokio::time::timeout(WAKE_TIMEOUT, async {
        let mut stream = connect_tls(&endpoint).await?;
        wake_over(&mut stream, &endpoint.host, &path, access_token, vm_id).await
    })
    .await;
    match sent {
        Ok(Ok(answer)) => answer,
        Ok(Err(e)) => {
            log::warn!("VM wake failed: {e}");
            none
        }
        Err(_) => {
            log::warn!("VM wake failed: request timed out");
            none
        }
    }
}

async fn wake_over<S>(
    stream: &mut S,
    host: &str,
    path: &str,
    access_token: &str,
    vm_id: &str,
) -> Result<WakeAnswer, ApiError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let body = serde_json::to_vec(&serde_json::json!({ "vm_id": vm_id }))
        .map_err(|_| ApiError::BadResponse)?;
    let auth = format!("Bearer {access_token}");
    let ua = user_agent();
    let headers = [
        HttpHeader {
            name: "Authorization",
            value: &auth,
        },
        HttpHeader {
            name: "X-API-Version",
            value: "1.0.0",
        },
        HttpHeader {
            name: "Content-Type",
            value: "application/json",
        },
        HttpHeader {
            name: "User-Agent",
            value: &ua,
        },
    ];
    let resp = http::request(stream, host, "POST", path, &headers, &body).await?;
    let hinted = matches!(resp.status, 429 | 503);
    Ok(WakeAnswer {
        status: Some(resp.status),
        retry_after: if hinted {
            parse_retry_after(resp.retry_after.as_deref())
        } else {
            None
        },
    })
}

fn parse_tokens(body: &[u8]) -> Result<Tokens, ApiError> {
    let mut data: Value = serde_json::from_slice(body).map_err(|_| ApiError::BadResponse)?;
    if let Some(payload) = data.get("payload").filter(|p| p.is_object()).cloned() {
        data = payload;
    }
    let obj = data.as_object().ok_or(ApiError::BadResponse)?;
    let access = obj.get("access_token").and_then(Value::as_str);
    let refresh = obj.get("refresh_token").and_then(Value::as_str);
    match (access, refresh) {
        (Some(a), Some(r)) if !a.is_empty() && !r.is_empty() => Ok(Tokens {
            access_token: a.to_owned(),
            refresh_token: r.to_owned(),
        }),
        _ => Err(ApiError::BadResponse),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_root_defaults_and_strips_slashes() {
        assert_eq!(api_root(""), "https://api.muse.ai");
        assert_eq!(api_root("https://x.example/"), "https://x.example");
    }

    #[test]
    fn parse_root_splits_host_port_path() {
        let e = parse_root("https://host.example:8443/hatch").unwrap();
        assert_eq!(e.host, "host.example");
        assert_eq!(e.port, 8443);
        assert_eq!(e.base_path, "/hatch");
        let e = parse_root("https://api.muse.ai").unwrap();
        assert_eq!(e.port, 443);
        assert_eq!(e.base_path, "");
    }

    #[test]
    fn parse_root_rejects_non_https() {
        assert!(parse_root("http://x").is_err());
        assert!(parse_root("ftp://x").is_err());
    }

    #[test]
    fn vm_list_parsed_and_default_detected() {
        let body = br#"{"vm_list":[
            {"vm_ws_url":"wss://a","vm_auth_token":"t1","vm_name":"A","vm_id":"id1"},
            {"vm_url":"wss://b","vm_auth_token":"t2","vm_name":"B","vm_id":"id2","default":true}
        ]}"#;
        let vms = parse_vm_list(body).unwrap();
        assert_eq!(vms.len(), 2);
        assert!(!vms[0].is_default);
        assert!(vms[1].is_default);
        assert_eq!(vms[1].vm_url, "wss://b");
    }

    #[test]
    fn vm_list_skips_incomplete_entries_and_rejects_errors() {
        let vms = parse_vm_list(br#"{"vm_list":[{"vm_url":"wss://a"}]}"#).unwrap();
        assert!(vms.is_empty());
        assert!(parse_vm_list(br#"{"error_title":"nope"}"#).is_err());
        assert!(parse_vm_list(br#"[]"#).is_err());
    }

    #[test]
    fn tokens_unwrap_payload_and_require_both() {
        let t = parse_tokens(br#"{"payload":{"access_token":"a","refresh_token":"r"}}"#).unwrap();
        assert_eq!(t.access_token, "a");
        assert_eq!(t.refresh_token, "r");
        assert!(parse_tokens(br#"{"access_token":"a"}"#).is_err());
    }

    #[test]
    fn user_agent_has_marker() {
        assert!(user_agent().contains("goblin-link-rs/"));
        assert!(user_agent().starts_with("musegadget/"));
    }

    async fn wake_exchange(reply: &'static [u8]) -> (WakeAnswer, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut client, mut server) = tokio::io::duplex(8192);
        let peer = tokio::spawn(async move {
            let mut got = Vec::new();
            let mut chunk = [0u8; 1024];
            // The request ends with its JSON body; read until it is complete.
            while !got.ends_with(b"}") {
                let n = server.read(&mut chunk).await.unwrap();
                assert!(n > 0, "request ended early");
                got.extend_from_slice(&chunk[..n]);
            }
            server.write_all(reply).await.unwrap();
            server.shutdown().await.unwrap();
            String::from_utf8(got).unwrap()
        });
        let answer = wake_over(&mut client, "api.test", "/vm/wake", "tok-synthetic", "vm-1")
            .await
            .unwrap();
        (answer, peer.await.unwrap())
    }

    #[tokio::test]
    async fn wake_posts_the_vm_id_with_the_bearer() {
        let (answer, req) = wake_exchange(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
        assert_eq!(answer.status, Some(200));
        assert_eq!(answer.retry_after, None);
        assert!(req.starts_with("POST /vm/wake HTTP/1.1\r\n"), "{req}");
        assert!(req.contains("Authorization: Bearer tok-synthetic\r\n"));
        assert!(req.contains("Content-Type: application/json\r\n"));
        assert!(req.ends_with(r#"{"vm_id":"vm-1"}"#));
    }

    #[tokio::test]
    async fn wake_keeps_retry_after_only_on_429_and_503() {
        let (a, _) =
            wake_exchange(b"HTTP/1.1 429 Slow\r\nRetry-After: 90\r\nContent-Length: 0\r\n\r\n")
                .await;
        assert_eq!(a.status, Some(429));
        assert_eq!(a.retry_after, Some(Duration::from_secs(90)));
        let (a, _) =
            wake_exchange(b"HTTP/1.1 503 Busy\r\nRetry-After: 7\r\nContent-Length: 0\r\n\r\n")
                .await;
        assert_eq!(a.retry_after, Some(Duration::from_secs(7)));
        let (a, _) =
            wake_exchange(b"HTTP/1.1 404 No\r\nRetry-After: 7\r\nContent-Length: 0\r\n\r\n").await;
        assert_eq!((a.status, a.retry_after), (Some(404), None));
    }

    #[test]
    fn retry_after_takes_seconds_and_caps_them() {
        assert_eq!(
            parse_retry_after(Some(" 30 ")),
            Some(Duration::from_secs(30))
        );
        assert_eq!(parse_retry_after(Some("0")), Some(Duration::ZERO));
        assert_eq!(
            parse_retry_after(Some("999999999999999999999999")),
            Some(Duration::from_secs(RETRY_AFTER_MAX_S))
        );
        assert_eq!(
            parse_retry_after(Some("172800")),
            Some(Duration::from_secs(RETRY_AFTER_MAX_S))
        );
        for bad in [
            "",
            "-5",
            "+5",
            "1.5",
            "Wed, 21 Oct 2026 07:28:00 GMT",
            "soon",
        ] {
            assert_eq!(parse_retry_after(Some(bad)), None, "{bad}");
        }
        assert_eq!(parse_retry_after(None), None);
    }

    #[test]
    fn wake_id_is_the_vm_id_or_the_host_label_never_the_name() {
        let vm = |url: &str, id: &str, name: &str| Vm {
            vm_url: url.into(),
            vm_auth_token: "t".into(),
            vm_name: name.into(),
            vm_id: id.into(),
            is_default: false,
        };
        assert_eq!(
            wake_vm_id(&vm("wss://x.example/", "id-9", "n")).as_deref(),
            Some("id-9")
        );
        assert_eq!(
            wake_vm_id(&vm("wss://abc-123.vm.example/ws", "", "n")).as_deref(),
            Some("abc-123")
        );
        assert_eq!(wake_vm_id(&vm("wss://localhost/", "", "name")), None);
        assert_eq!(wake_vm_id(&vm("wss://a_b.example/", "", "name")), None);
        assert_eq!(wake_vm_id(&vm("no-scheme.example", "", "name")), None);
        assert_eq!(wake_vm_id(&vm("wss://.example/", "", "name")), None);
    }

    #[test]
    fn wake_jitter_stays_below_one() {
        for _ in 0..100 {
            let j = wake_jitter();
            assert!((0.0..1.0).contains(&j));
        }
    }

    #[test]
    fn tokens_debug_is_redacted() {
        let t = Tokens {
            access_token: "secret".into(),
            refresh_token: "secret".into(),
        };
        assert_eq!(format!("{t:?}"), "Tokens(<redacted>)");
    }
}
