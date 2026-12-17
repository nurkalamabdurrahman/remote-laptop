mod auth;
mod config;
mod input;
mod protocol;
mod screen;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::BufReader;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Query, State};
use axum::http::{header, HeaderMap, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HttpBuilder;
use rand::RngCore;
use rust_embed::RustEmbed;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio_rustls::TlsAcceptor;
use tower::Service;

use crate::auth::verify_token;
use crate::config::{
    build_bind_addrs, check_firewall_rule_exists, check_tailscale_installed, configure_firewall,
    configure_tailscale, detect_network_ips, generate_hex_token_32, generate_pin_6,
    is_tailscale_ipv4, load_config, load_trusted_devices, save_env_pin, save_env_token,
    save_trusted_devices, AppConfig, BindMode, NetworkSnapshot, TrustedDevice,
};
use crate::protocol::{decode_client_message, encode_cursor_sync, encode_rtt_pong, ClientMessage};
use crate::screen::{spawn_screen_worker, StreamControls};

#[derive(RustEmbed)]
#[folder = "dist/"]
struct WebAssets;

#[derive(Clone, Copy)]
struct PeerIp(IpAddr);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApprovalPolicy {
    AutoPin,
    ManualGate,
}

impl ApprovalPolicy {
    fn as_str(self) -> &'static str {
        match self {
            ApprovalPolicy::AutoPin => "auto",
            ApprovalPolicy::ManualGate => "manual",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingStatus {
    Pending,
    Approved,
    Denied,
}

#[derive(Clone)]
struct PendingRequest {
    id: String,
    ip: String,
    device: String,
    device_id: String,
    status: PendingStatus,
}

#[derive(Clone)]
struct ConnectedClient {
    ip: String,
    device: String,
    device_id: String,
    device_token: String,
}

struct ActiveSession {
    id: u64,
    client: ConnectedClient,
    cancel_tx: Option<oneshot::Sender<()>>,
}

#[derive(Clone)]
struct Permissions {
    allow_screen: Arc<AtomicBool>,
    allow_mouse: Arc<AtomicBool>,
    allow_keyboard: Arc<AtomicBool>,
    force_eco: Arc<AtomicBool>,
    keep_awake: Arc<AtomicBool>,
}

#[derive(Clone)]
struct AppState {
    config: Arc<AppConfig>,
    scheme: &'static str,
    auth_token: Arc<RwLock<String>>,
    session_pin: Arc<RwLock<String>>,
    approval_policy: Arc<RwLock<ApprovalPolicy>>,
    permissions: Permissions,
    pending_requests: Arc<RwLock<HashMap<String, PendingRequest>>>,
    trusted_devices: Arc<RwLock<Vec<TrustedDevice>>>,
    connected_client: Arc<RwLock<Option<ConnectedClient>>>,
    network: Arc<RwLock<NetworkSnapshot>>,
    session_active: Arc<AtomicBool>,
    bytes_sent: Arc<AtomicU64>,
    active_session_ctrl: Arc<Mutex<Option<ActiveSession>>>,
    next_session_id: Arc<AtomicU64>,
    controls: StreamControls,
    frame_rx: watch::Receiver<Arc<Vec<u8>>>,
    cursor_rx: watch::Receiver<[u8; 5]>,
}

fn cancel_active_session(state: &AppState) -> bool {
    let tx = {
        let Ok(mut guard) = state.active_session_ctrl.lock() else {
            return false;
        };
        guard.as_mut().and_then(|s| s.cancel_tx.take())
    };
    if let Some(tx) = tx {
        let _ = tx.send(());
        true
    } else {
        false
    }
}

fn current_token(state: &AppState) -> String {
    state
        .auth_token
        .read()
        .map(|g| g.clone())
        .unwrap_or_else(|_| state.config.auth_token.clone())
}

fn current_pin(state: &AppState) -> String {
    state
        .session_pin
        .read()
        .map(|g| g.clone())
        .unwrap_or_else(|_| state.config.session_pin.clone())
}

fn find_trusted_by_token(state: &AppState, provided: &str) -> Option<TrustedDevice> {
    if provided.is_empty() {
        return None;
    }
    let guard = state.trusted_devices.read().ok()?;
    for dev in guard.iter() {
        if verify_token(&dev.token, provided) {
            return Some(dev.clone());
        }
    }
    None
}

fn find_trusted_by_id(state: &AppState, device_id: &str) -> Option<TrustedDevice> {
    if device_id.is_empty() {
        return None;
    }
    let guard = state.trusted_devices.read().ok()?;
    guard.iter().find(|d| d.id == device_id).cloned()
}

fn verify_secret(state: &AppState, provided: &str) -> bool {
    if provided.is_empty() {
        return false;
    }
    let tok = current_token(state);
    let pin = current_pin(state);
    verify_token(&tok, provided) || verify_token(&pin, provided)
}

/// Returns None if unauthorized; Some(Some(dev)) if matched permanent trusted device token;
/// Some(None) if matched host AUTH_TOKEN or SESSION_PIN.
fn verify_secret_or_trusted(state: &AppState, provided: &str) -> Option<Option<TrustedDevice>> {
    if provided.is_empty() {
        return None;
    }
    if let Some(dev) = find_trusted_by_token(state, provided) {
        return Some(Some(dev));
    }
    if verify_secret(state, provided) {
        return Some(None);
    }
    None
}

fn upsert_trusted_device(
    state: &AppState,
    device_id: &str,
    device_name: &str,
    ip: &str,
) -> TrustedDevice {
    let resolved_id = if device_id.is_empty() {
        format!("{}{}", random_req_id(), random_req_id())
    } else {
        device_id.to_owned()
    };

    if let Ok(mut guard) = state.trusted_devices.write() {
        if let Some(pos) = guard.iter().position(|d| d.id == resolved_id) {
            let mut rec = guard.remove(pos);
            if !device_name.is_empty() {
                rec.device_name = device_name.to_owned();
            }
            if !ip.is_empty() {
                rec.ip = ip.to_owned();
            }
            guard.insert(0, rec.clone());
            save_trusted_devices(&guard);
            return rec;
        }

        let permanent_token = format!("{}{}", generate_hex_token_32(), generate_hex_token_32());
        let rec = TrustedDevice {
            id: resolved_id,
            token: permanent_token,
            device_name: device_name.to_owned(),
            ip: ip.to_owned(),
        };
        guard.insert(0, rec.clone());
        if guard.len() > 30 {
            guard.truncate(30);
        }
        save_trusted_devices(&guard);
        return rec;
    }

    TrustedDevice {
        id: resolved_id,
        token: format!("{}{}", generate_hex_token_32(), generate_hex_token_32()),
        device_name: device_name.to_owned(),
        ip: ip.to_owned(),
    }
}

fn is_same_active_device(state: &AppState, device_id: &str, provided_secret: &str) -> bool {
    let guard = match state.connected_client.read() {
        Ok(g) => g,
        Err(_) => return false,
    };
    let Some(active) = guard.as_ref() else {
        return false;
    };
    (!device_id.is_empty() && active.device_id == device_id)
        || (!provided_secret.is_empty() && verify_token(&active.device_token, provided_secret))
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn sanitize_device_id(raw: Option<&str>) -> String {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return String::new();
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        trimmed.to_string()
    } else {
        String::new()
    }
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix("rl_auth=") {
            let clean = val.trim();
            if !clean.is_empty() {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

fn extract_secret(headers: &HeaderMap, params: &HashMap<String, String>) -> String {
    params
        .get("token")
        .or_else(|| params.get("pin"))
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| extract_cookie_token(headers))
        .unwrap_or_default()
}

fn json_response_with_cookie(status: StatusCode, body: String, token: &str) -> Response {
    let cookie = format!("rl_auth={token}; Path=/; Max-Age=31536000; SameSite=Lax");
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::SET_COOKIE, cookie)
        .body(Body::from(body))
        .unwrap()
}

fn sanitize_device(raw: Option<&str>) -> String {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return "Phone Chrome".to_string();
    }
    trimmed.chars().take(40).collect()
}

fn random_req_id() -> String {
    let mut b = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut b);
    format!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3])
}

fn json_string_array<I: ToString>(items: &[I]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&item.to_string());
        out.push('"');
    }
    out.push(']');
    out
}

fn json_response(status: StatusCode, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap()
}

async fn static_handler(Extension(PeerIp(peer_ip)): Extension<PeerIp>, uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');
    if (raw_path == "host" || raw_path.starts_with("host/")) && !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host console is localhost-only").into_response();
    }

    let path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    if let Some(file) = WebAssets::get(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime.as_ref())
            .body(Body::from(file.data))
            .unwrap();
    }

    if let Some(index) = WebAssets::get("index.html") {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .body(Body::from(index.data))
            .unwrap();
    }

    StatusCode::NOT_FOUND.into_response()
}

async fn host_info_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    let fresh_net = detect_network_ips();
    if let Ok(mut guard) = state.network.write() {
        *guard = fresh_net.clone();
    }

    let token = current_token(&state);
    let pin = current_pin(&state);
    let policy = state
        .approval_policy
        .read()
        .map(|g| *g)
        .unwrap_or(ApprovalPolicy::AutoPin);
    let firewall_ready = check_firewall_rule_exists();
    let tailscale_installed = check_tailscale_installed();
    let lan_json = json_string_array(&fresh_net.lan_ips);
    let ts_json = json_string_array(&fresh_net.tailscale_ips);
    let active_session = state.session_active.load(Ordering::SeqCst);
    let bytes_sent = state.bytes_sent.load(Ordering::Relaxed);
    let quality = state.controls.quality.load(Ordering::Relaxed);
    let max_fps = state.controls.max_fps.load(Ordering::Relaxed);

    let p_screen = state.permissions.allow_screen.load(Ordering::Relaxed);
    let p_mouse = state.permissions.allow_mouse.load(Ordering::Relaxed);
    let p_keyboard = state.permissions.allow_keyboard.load(Ordering::Relaxed);
    let p_eco = state.permissions.force_eco.load(Ordering::Relaxed);
    let p_awake = state.permissions.keep_awake.load(Ordering::Relaxed);

    let (trusted_count, trusted_json) = match state.trusted_devices.read() {
        Ok(guard) => {
            let mut arr = String::from("[");
            for (idx, d) in guard.iter().enumerate() {
                if idx > 0 {
                    arr.push(',');
                }
                arr.push_str(&format!(
                    "{{\"id\":\"{}\",\"device\":\"{}\",\"ip\":\"{}\"}}",
                    json_escape(&d.id),
                    json_escape(&d.device_name),
                    json_escape(&d.ip)
                ));
            }
            arr.push(']');
            (guard.len(), arr)
        }
        Err(_) => (0, "[]".to_string()),
    };

    let connected_json = match state.connected_client.read().ok().and_then(|g| g.clone()) {
        Some(c) if active_session => format!(
            "{{\"ip\":\"{}\",\"device\":\"{}\"}}",
            json_escape(&c.ip),
            json_escape(&c.device)
        ),
        _ => "null".to_string(),
    };

    let mut pending_json = String::from("[");
    if let Ok(guard) = state.pending_requests.read() {
        let mut first = true;
        for req in guard.values() {
            if req.status == PendingStatus::Pending {
                if !first {
                    pending_json.push(',');
                }
                first = false;
                pending_json.push_str(&format!(
                    "{{\"id\":\"{}\",\"ip\":\"{}\",\"device\":\"{}\"}}",
                    json_escape(&req.id),
                    json_escape(&req.ip),
                    json_escape(&req.device)
                ));
            }
        }
    }
    pending_json.push(']');

    let body = format!(
        "{{\"mode\":\"{}\",\"port\":{},\"scheme\":\"{}\",\"token\":\"{}\",\"pin\":\"{}\",\"policy\":\"{}\",\"permissions\":{{\"screen\":{},\"mouse\":{},\"keyboard\":{},\"eco\":{},\"awake\":{}}},\"trusted_count\":{},\"trusted_devices\":{},\"firewall_ready\":{},\"tailscale_installed\":{},\"lan_ips\":{},\"tailscale_ips\":{},\"active_session\":{},\"connected\":{},\"pending\":{},\"bytes_sent\":{},\"quality\":{},\"max_fps\":{}}}",
        state.config.mode.as_str(),
        state.config.port,
        state.scheme,
        token,
        pin,
        policy.as_str(),
        p_screen,
        p_mouse,
        p_keyboard,
        p_eco,
        p_awake,
        trusted_count,
        trusted_json,
        firewall_ready,
        tailscale_installed,
        lan_json,
        ts_json,
        active_session,
        connected_json,
        pending_json,
        bytes_sent,
        quality,
        max_fps
    );

    json_response(StatusCode::OK, body)
}

async fn rotate_token_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    // Lock PIN while any phone (LAN or Internet) is connected
    if state.session_active.load(Ordering::SeqCst) {
        return json_response(
            StatusCode::CONFLICT,
            "{\"error\":\"PIN terkunci selama perangkat terhubung\"}".to_string(),
        );
    }

    let next_tok = generate_hex_token_32();
    let next_pin = generate_pin_6();
    save_env_token(&next_tok);
    save_env_pin(&next_pin);
    if let Ok(mut guard) = state.auth_token.write() {
        *guard = next_tok.clone();
    }
    if let Ok(mut guard) = state.session_pin.write() {
        *guard = next_pin.clone();
    }
    if let Ok(mut guard) = state.pending_requests.write() {
        guard.clear();
    }

    json_response(
        StatusCode::OK,
        format!("{{\"token\":\"{next_tok}\",\"pin\":\"{next_pin}\"}}"),
    )
}

async fn revoke_device_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }
    let target_id = params.get("id").map(String::as_str).unwrap_or("");
    if !target_id.is_empty() {
        let mut removed = false;
        if let Ok(mut guard) = state.trusted_devices.write() {
            let before = guard.len();
            guard.retain(|d| d.id != target_id);
            if guard.len() != before {
                save_trusted_devices(&guard);
                removed = true;
            }
        }
        if removed {
            let should_kick = state
                .connected_client
                .read()
                .ok()
                .and_then(|g| g.as_ref().map(|c| c.device_id == target_id))
                .unwrap_or(false);
            if should_kick {
                cancel_active_session(&state);
            }
        }
    }
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn revoke_all_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }
    if let Ok(mut guard) = state.trusted_devices.write() {
        guard.clear();
        save_trusted_devices(&guard);
    }
    if let Ok(mut guard) = state.pending_requests.write() {
        guard.clear();
    }
    cancel_active_session(&state);
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn policy_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    let next = match params.get("policy").map(String::as_str) {
        Some("manual") => ApprovalPolicy::ManualGate,
        _ => ApprovalPolicy::AutoPin,
    };
    if let Ok(mut guard) = state.approval_policy.write() {
        *guard = next;
    }
    if next == ApprovalPolicy::AutoPin {
        if let Ok(mut guard) = state.pending_requests.write() {
            guard.clear();
        }
    }

    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn permissions_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    if let Some(v) = params.get("screen") {
        let on = v == "1" || v == "true";
        let prev = state.permissions.allow_screen.swap(on, Ordering::Relaxed);
        if !prev && on {
            state.controls.force_keyframe.store(true, Ordering::Relaxed);
        }
    }
    if let Some(v) = params.get("mouse") {
        state
            .permissions
            .allow_mouse
            .store(v == "1" || v == "true", Ordering::Relaxed);
    }
    if let Some(v) = params.get("keyboard") {
        state
            .permissions
            .allow_keyboard
            .store(v == "1" || v == "true", Ordering::Relaxed);
    }
    if let Some(v) = params.get("eco") {
        let on = v == "1" || v == "true";
        state.permissions.force_eco.store(on, Ordering::Relaxed);
        state.controls.force_keyframe.store(true, Ordering::Relaxed);
    }
    if let Some(v) = params.get("awake") {
        let on = v == "1" || v == "true";
        state.permissions.keep_awake.store(on, Ordering::Relaxed);
    }

    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn approve_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }
    let mut approved_info: Option<(String, String, String)> = None;
    if let Some(id) = params.get("id") {
        if let Ok(mut guard) = state.pending_requests.write() {
            if let Some(req) = guard.get_mut(id) {
                req.status = PendingStatus::Approved;
                approved_info = Some((req.device_id.clone(), req.device.clone(), req.ip.clone()));
            }
        }
    }
    if let Some((dev_id, dev_name, ip)) = approved_info {
        let _ = upsert_trusted_device(&state, &dev_id, &dev_name, &ip);
    }
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn deny_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }
    if let Some(id) = params.get("id") {
        if let Ok(mut guard) = state.pending_requests.write() {
            if let Some(req) = guard.get_mut(id) {
                req.status = PendingStatus::Denied;
            }
        }
    }
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn firewall_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    let enable = match params
        .get("action")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("on" | "enable" | "open" | "1" | "true") => true,
        Some("off" | "disable" | "close" | "0" | "false") => false,
        _ => {
            return json_response(
                StatusCode::BAD_REQUEST,
                "{\"ok\":false,\"error\":\"Invalid action (use on or off)\"}".to_string(),
            );
        }
    };

    let port = state.config.port;
    let res = tokio::task::spawn_blocking(move || configure_firewall(enable, port))
        .await
        .unwrap_or_else(|e| Err(format!("Task error: {e}")));
    let fw_ready = check_firewall_rule_exists();

    match res {
        Ok(msg) => json_response(
            StatusCode::OK,
            format!(
                "{{\"ok\":true,\"firewall_ready\":{},\"message\":\"{}\"}}",
                fw_ready,
                json_escape(&msg)
            ),
        ),
        Err(err) => json_response(
            StatusCode::FORBIDDEN,
            format!(
                "{{\"ok\":false,\"firewall_ready\":{},\"error\":\"{}\"}}",
                fw_ready,
                json_escape(&err)
            ),
        ),
    }
}

async fn tailscale_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    let enable = match params
        .get("action")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("on" | "up" | "enable" | "1" | "true") => true,
        Some("off" | "down" | "disable" | "close" | "0" | "false") => false,
        _ => {
            return json_response(
                StatusCode::BAD_REQUEST,
                "{\"ok\":false,\"error\":\"Invalid action (use on or off)\"}".to_string(),
            );
        }
    };

    let res = tokio::task::spawn_blocking(move || configure_tailscale(enable))
        .await
        .unwrap_or_else(|e| Err((format!("Task error: {e}"), None)));

    let fresh_net = detect_network_ips();
    let ts_json = json_string_array(&fresh_net.tailscale_ips);
    if let Ok(mut guard) = state.network.write() {
        *guard = fresh_net;
    }

    match res {
        Ok(msg) => json_response(
            StatusCode::OK,
            format!(
                "{{\"ok\":true,\"tailscale_ips\":{},\"message\":\"{}\"}}",
                ts_json,
                json_escape(&msg)
            ),
        ),
        Err((err, auth_url)) => {
            let auth_json = match auth_url {
                Some(url) => format!("\"{}\"", json_escape(&url)),
                None => "null".to_string(),
            };
            json_response(
                StatusCode::BAD_GATEWAY,
                format!(
                    "{{\"ok\":false,\"tailscale_ips\":{},\"error\":\"{}\",\"auth_url\":{}}}",
                    ts_json,
                    json_escape(&err),
                    auth_json
                ),
            )
        }
    }
}

async fn disconnect_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    cancel_active_session(&state);
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn auth_check_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    let secret = extract_secret(&headers, &params);
    let Some(matched_trusted) = verify_secret_or_trusted(&state, &secret) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized: invalid PIN/token").into_response();
    };

    let device_id = sanitize_device_id(params.get("device_id").map(String::as_str));
    let eff_device_id = if device_id.is_empty() {
        matched_trusted
            .as_ref()
            .map(|d| d.id.clone())
            .unwrap_or_default()
    } else {
        device_id
    };

    if state.session_active.load(Ordering::SeqCst)
        && !is_same_active_device(&state, &eff_device_id, &secret)
    {
        return (
            StatusCode::CONFLICT,
            "Single-Session Lock: another controller is already active",
        )
            .into_response();
    }

    let device = sanitize_device(params.get("device").map(String::as_str));
    let peer_str = peer_ip.to_string();
    let policy = state
        .approval_policy
        .read()
        .map(|g| *g)
        .unwrap_or(ApprovalPolicy::AutoPin);
    let already_trusted =
        matched_trusted.is_some() || find_trusted_by_id(&state, &eff_device_id).is_some();

    if policy == ApprovalPolicy::AutoPin || already_trusted {
        let dev = upsert_trusted_device(&state, &eff_device_id, &device, &peer_str);
        return json_response_with_cookie(
            StatusCode::OK,
            format!(
                "{{\"status\":\"approved\",\"token\":\"{}\",\"device_id\":\"{}\"}}",
                dev.token,
                json_escape(&dev.id)
            ),
            &dev.token,
        );
    }

    // Manual Gate approval queue
    if let Some(req_id) = params.get("req_id").filter(|s| !s.is_empty()) {
        if let Ok(guard) = state.pending_requests.read() {
            if let Some(entry) = guard.get(req_id) {
                return match entry.status {
                    PendingStatus::Approved => {
                        let dev = upsert_trusted_device(&state, &eff_device_id, &device, &peer_str);
                        json_response_with_cookie(
                            StatusCode::OK,
                            format!(
                                "{{\"status\":\"approved\",\"req_id\":\"{}\",\"token\":\"{}\",\"device_id\":\"{}\"}}",
                                json_escape(req_id),
                                dev.token,
                                json_escape(&dev.id)
                            ),
                            &dev.token,
                        )
                    }
                    PendingStatus::Denied => {
                        json_response(StatusCode::FORBIDDEN, "{\"status\":\"denied\"}".to_string())
                    }
                    PendingStatus::Pending => json_response(
                        StatusCode::ACCEPTED,
                        format!("{{\"status\":\"pending\",\"req_id\":\"{}\"}}", json_escape(req_id)),
                    ),
                };
            }
        }
    }

    let id = random_req_id();
    if let Ok(mut guard) = state.pending_requests.write() {
        if guard.len() > 32 {
            guard.clear();
        }
        guard.insert(
            id.clone(),
            PendingRequest {
                id: id.clone(),
                ip: peer_str,
                device,
                device_id: eff_device_id,
                status: PendingStatus::Pending,
            },
        );
    }

    json_response(
        StatusCode::ACCEPTED,
        format!("{{\"status\":\"pending\",\"req_id\":\"{id}\"}}"),
    )
}

async fn ws_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    let secret = extract_secret(&headers, &params);
    let Some(matched_trusted) = verify_secret_or_trusted(&state, &secret) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized: invalid PIN/token").into_response();
    };

    let raw_device_id = sanitize_device_id(params.get("device_id").map(String::as_str));
    let eff_device_id = if raw_device_id.is_empty() {
        matched_trusted
            .as_ref()
            .map(|d| d.id.clone())
            .unwrap_or_default()
    } else {
        raw_device_id
    };
    let device = sanitize_device(params.get("device").map(String::as_str));
    let peer_str = peer_ip.to_string();

    let policy = state
        .approval_policy
        .read()
        .map(|g| *g)
        .unwrap_or(ApprovalPolicy::AutoPin);
    let already_trusted =
        matched_trusted.is_some() || find_trusted_by_id(&state, &eff_device_id).is_some();

    if policy == ApprovalPolicy::ManualGate && !already_trusted {
        let approved = params
            .get("req_id")
            .and_then(|id| {
                state
                    .pending_requests
                    .write()
                    .ok()
                    .and_then(|mut guard| match guard.get(id).map(|r| r.status) {
                        Some(PendingStatus::Approved) => {
                            guard.remove(id);
                            Some(true)
                        }
                        _ => None,
                    })
            })
            .unwrap_or(false);
        if !approved {
            return (
                StatusCode::FORBIDDEN,
                "Manual Gate: host approval required on PC",
            )
                .into_response();
        }
    }

    let trusted = upsert_trusted_device(&state, &eff_device_id, &device, &peer_str);
    let client = ConnectedClient {
        ip: peer_str,
        device: trusted.device_name,
        device_id: trusted.id,
        device_token: trusted.token,
    };

    let new_session_id = state.next_session_id.fetch_add(1, Ordering::SeqCst);
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();

    // Atomic per-session registration and seamless same-device takeover
    let mut conflict = false;
    let mut old_cancel: Option<oneshot::Sender<()>> = None;
    {
        let Ok(mut ctrl_guard) = state.active_session_ctrl.lock() else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Session state lock poisoned",
            )
                .into_response();
        };

        if let Some(existing) = ctrl_guard.as_mut() {
            let same_device = (!eff_device_id.is_empty() && existing.client.device_id == eff_device_id)
                || (!secret.is_empty() && verify_token(&existing.client.device_token, &secret));
            if !same_device {
                conflict = true;
            } else {
                old_cancel = existing.cancel_tx.take();
                *existing = ActiveSession {
                    id: new_session_id,
                    client: client.clone(),
                    cancel_tx: Some(cancel_tx),
                };
            }
        } else {
            *ctrl_guard = Some(ActiveSession {
                id: new_session_id,
                client: client.clone(),
                cancel_tx: Some(cancel_tx),
            });
        }

        if !conflict {
            if let Ok(mut g) = state.connected_client.write() {
                *g = Some(client);
            }
            state.session_active.store(true, Ordering::SeqCst);
        }
    }

    if conflict {
        return (
            StatusCode::CONFLICT,
            "Single-Session Lock: another controller is already active",
        )
            .into_response();
    }

    if let Some(tx) = old_cancel {
        let _ = tx.send(());
    }

    let is_wan = match peer_ip {
        IpAddr::V4(v4) => is_tailscale_ipv4(v4),
        IpAddr::V6(_) => false,
    };

    ws.on_upgrade(move |socket| handle_socket(socket, state, new_session_id, cancel_rx, is_wan))
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    session_id: u64,
    mut cancel_rx: oneshot::Receiver<()>,
    is_wan: bool,
) {
    struct SessionGuard {
        session_id: u64,
        state: AppState,
    }
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            let should_clear = if let Ok(mut ctrl) = self.state.active_session_ctrl.lock() {
                if ctrl.as_ref().map(|s| s.id) == Some(self.session_id) {
                    *ctrl = None;
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if should_clear {
                self.state.controls.has_client.store(false, Ordering::SeqCst);
                self.state.controls.is_wan_client.store(false, Ordering::Relaxed);
                self.state.controls.frame_queued.store(false, Ordering::Release);
                self.state.controls.in_flight_frames.store(0, Ordering::Release);
                self.state.session_active.store(false, Ordering::SeqCst);
                if let Ok(mut g) = self.state.connected_client.write() {
                    *g = None;
                }
            }
        }
    }

    let _guard = SessionGuard {
        session_id,
        state: state.clone(),
    };

    if let Ok(g) = state.connected_client.read() {
        if let Some(c) = g.as_ref() {
            println!(
                "[WS] connected #{session_id} ({} / {}) [{}]",
                c.ip,
                c.device,
                if is_wan { "WAN/Tailscale" } else { "LAN" }
            );
        }
    }

    state.controls.is_wan_client.store(is_wan, Ordering::Relaxed);
    state.controls.frame_queued.store(false, Ordering::Release);
    state.controls.in_flight_frames.store(0, Ordering::Release);
    state.controls.force_keyframe.store(true, Ordering::Relaxed);
    state.controls.has_client.store(true, Ordering::SeqCst);

    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut frame_rx = state.frame_rx.clone();
    let mut cursor_rx = state.cursor_rx.clone();
    let _ = frame_rx.borrow_and_update();

    let mut oldest_inflight_at: Option<Instant> = None;
    let mut last_cursor_push = Instant::now() - Duration::from_secs(1);
    let mut last_client_msg = Instant::now();
    let mut heartbeat_check = tokio::time::interval(Duration::from_secs(10));
    let mut ack_watchdog = tokio::time::interval(Duration::from_millis(150));
    let close_reason;

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                close_reason = "taken_over_or_revoked";
                let _ = ws_tx.send(Message::Close(None)).await;
                let _ = ws_tx.close().await;
                break;
            }
            _ = heartbeat_check.tick() => {
                if last_client_msg.elapsed() >= Duration::from_secs(35) {
                    close_reason = "heartbeat_timeout";
                    let _ = ws_tx.send(Message::Close(None)).await;
                    let _ = ws_tx.close().await;
                    break;
                }
                if ws_tx.send(Message::Ping(Vec::new())).await.is_err() {
                    close_reason = "ping_send_failed";
                    break;
                }
            }
            _ = ack_watchdog.tick() => {
                if oldest_inflight_at.map(|t| t.elapsed() >= Duration::from_millis(450)).unwrap_or(false) {
                    oldest_inflight_at = None;
                    state.controls.frame_queued.store(false, Ordering::Release);
                    state.controls.in_flight_frames.store(0, Ordering::Release);
                    state.controls.wake_capture.store(true, Ordering::Relaxed);
                }
            }
            res = frame_rx.changed() => {
                if res.is_err() {
                    close_reason = "frame_channel_closed";
                    break;
                }
                let pkt = frame_rx.borrow_and_update().clone();
                state.controls.frame_queued.store(false, Ordering::Release);
                if !pkt.is_empty() {
                    let len = pkt.len() as u64;
                    if ws_tx.send(Message::Binary((*pkt).clone())).await.is_err() {
                        close_reason = "frame_send_failed";
                        break;
                    }
                    state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    state.controls.in_flight_frames.fetch_add(1, Ordering::AcqRel);
                    if oldest_inflight_at.is_none() {
                        oldest_inflight_at = Some(Instant::now());
                    }
                }
            }
            res = cursor_rx.changed() => {
                if res.is_err() {
                    close_reason = "cursor_channel_closed";
                    break;
                }
                let pkt = *cursor_rx.borrow_and_update();
                if last_cursor_push.elapsed() >= Duration::from_millis(33) {
                    let len = pkt.len() as u64;
                    if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                        close_reason = "cursor_send_failed";
                        break;
                    }
                    state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    last_cursor_push = Instant::now();
                }
            }
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        last_client_msg = Instant::now();
                        if let Some(cmd) = decode_client_message(&bytes) {
                            match cmd {
                                ClientMessage::MouseMove { dx, dy } => {
                                    if state.permissions.allow_mouse.load(Ordering::Relaxed) {
                                        input::move_mouse_rel(dx, dy);
                                        if last_cursor_push.elapsed() >= Duration::from_millis(33) {
                                            let (cx, cy) = input::get_cursor_pos();
                                            let pkt = encode_cursor_sync(cx, cy);
                                            if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                                                close_reason = "mouse_cursor_send_failed";
                                                break;
                                            }
                                            state.bytes_sent.fetch_add(pkt.len() as u64, Ordering::Relaxed);
                                            last_cursor_push = Instant::now();
                                        }
                                    }
                                }
                                ClientMessage::MouseButton { button, action } => {
                                    if state.permissions.allow_mouse.load(Ordering::Relaxed) {
                                        input::mouse_button(button, action);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                                ClientMessage::MouseScroll { scroll_x, scroll_y } => {
                                    if state.permissions.allow_mouse.load(Ordering::Relaxed) {
                                        input::mouse_scroll(scroll_x, scroll_y);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                                ClientMessage::VkKey { vk_code, action } => {
                                    if state.permissions.allow_keyboard.load(Ordering::Relaxed) {
                                        input::key_vk(vk_code, action);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                                ClientMessage::TextUtf8(text) => {
                                    if state.permissions.allow_keyboard.load(Ordering::Relaxed) {
                                        input::inject_unicode_text(&text);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                                ClientMessage::StreamConfig { quality, max_fps } => {
                                    let prev_fps = state.controls.max_fps.swap(max_fps, Ordering::Relaxed);
                                    state.controls.quality.store(quality, Ordering::Relaxed);
                                    if prev_fps == 0 && max_fps > 0 {
                                        oldest_inflight_at = None;
                                        state.controls.frame_queued.store(false, Ordering::Release);
                                        state.controls.in_flight_frames.store(0, Ordering::Release);
                                        state.controls.force_keyframe.store(true, Ordering::Relaxed);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                                ClientMessage::RttPing { ts_ms, last_rtt } => {
                                    state.controls.rtt_ms.store(last_rtt, Ordering::Relaxed);
                                    let pong = encode_rtt_pong(ts_ms);
                                    if ws_tx.send(Message::Binary(pong.to_vec())).await.is_err() {
                                        close_reason = "pong_send_failed";
                                        break;
                                    }
                                    state.bytes_sent.fetch_add(pong.len() as u64, Ordering::Relaxed);
                                }
                                ClientMessage::FrameAck => {
                                    let prev = state
                                        .controls
                                        .in_flight_frames
                                        .try_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                                            Some(v.saturating_sub(1))
                                        })
                                        .unwrap_or(0);
                                    if prev <= 1 {
                                        oldest_inflight_at = None;
                                    } else {
                                        oldest_inflight_at = Some(Instant::now());
                                    }
                                    state.controls.wake_capture.store(true, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) | Some(Ok(Message::Text(_))) => {
                        last_client_msg = Instant::now();
                    }
                    Some(Ok(Message::Close(frame))) => {
                        close_reason = "client_close";
                        let _ = ws_tx.send(Message::Close(frame)).await;
                        let _ = ws_tx.close().await;
                        break;
                    }
                    None => {
                        close_reason = "ws_stream_eof";
                        break;
                    }
                    Some(Err(_)) => {
                        close_reason = "ws_stream_error";
                        break;
                    }
                }
            }
        }
    }
    println!("[WS] closed #{session_id}: {close_reason}");
}

fn load_tls_acceptor(cert_path: &str, key_path: &str) -> Result<TlsAcceptor, String> {
    let cert_file = fs::File::open(cert_path).map_err(|e| format!("TLS cert open: {e}"))?;
    let key_file = fs::File::open(key_path).map_err(|e| format!("TLS key open: {e}"))?;

    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut BufReader::new(cert_file))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("TLS cert parse: {e}"))?;

    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut BufReader::new(key_file))
        .map_err(|e| format!("TLS key parse: {e}"))?
        .ok_or_else(|| "No private key found in TLS_KEY".to_string())?;

    let provider = Arc::new(rustls_rustcrypto::provider());
    let tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("TLS config: {e}"))?;

    Ok(TlsAcceptor::from(Arc::new(tls_cfg)))
}

async fn serve_listener(listener: TcpListener, app: Router, tls: Option<TlsAcceptor>) {
    loop {
        let Ok((stream, peer_addr)) = listener.accept().await else {
            continue;
        };
        let _ = stream.set_nodelay(true);
        let app_clone = app.clone();
        let tls_clone = tls.clone();
        let peer_ip = PeerIp(peer_addr.ip());

        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |mut req: Request<hyper::body::Incoming>| {
                req.extensions_mut().insert(peer_ip);
                let mut svc = app_clone.clone();
                async move { svc.call(req).await }
            });

            if let Some(acceptor) = tls_clone {
                if let Ok(tls_stream) = acceptor.accept(stream).await {
                    let io = TokioIo::new(tls_stream);
                    let _ = HttpBuilder::new(TokioExecutor::new())
                        .serve_connection_with_upgrades(io, service)
                        .await;
                }
            } else {
                let io = TokioIo::new(stream);
                let _ = HttpBuilder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(io, service)
                    .await;
            }
        });
    }
}

#[tokio::main]
async fn main() {
    input::enable_dpi_awareness();
    let config = Arc::new(load_config());
    let controls = StreamControls::new(config.default_quality, config.max_fps);
    let permissions = Permissions {
        allow_screen: controls.allow_screen.clone(),
        allow_mouse: Arc::new(AtomicBool::new(true)),
        allow_keyboard: Arc::new(AtomicBool::new(true)),
        force_eco: controls.force_eco.clone(),
        keep_awake: controls.keep_awake_always.clone(),
    };
    let (frame_rx, cursor_rx) = spawn_screen_worker(controls.clone());

    let tls = match (&config.tls_cert, &config.tls_key) {
        (Some(c), Some(k)) => match load_tls_acceptor(c, k) {
            Ok(acc) => Some(acc),
            Err(e) => {
                eprintln!("[REMOTE.LAPTOP] TLS disabled ({e})");
                None
            }
        },
        _ => None,
    };
    let scheme: &'static str = if tls.is_some() { "https" } else { "http" };

    let initial_net = NetworkSnapshot {
        lan_ips: config.lan_ips.clone(),
        tailscale_ips: config.tailscale_ips.clone(),
    };

    let state = AppState {
        config: config.clone(),
        scheme,
        auth_token: Arc::new(RwLock::new(config.auth_token.clone())),
        session_pin: Arc::new(RwLock::new(config.session_pin.clone())),
        approval_policy: Arc::new(RwLock::new(ApprovalPolicy::AutoPin)),
        permissions,
        pending_requests: Arc::new(RwLock::new(HashMap::new())),
        trusted_devices: Arc::new(RwLock::new(load_trusted_devices())),
        connected_client: Arc::new(RwLock::new(None)),
        network: Arc::new(RwLock::new(initial_net)),
        session_active: Arc::new(AtomicBool::new(false)),
        bytes_sent: Arc::new(AtomicU64::new(0)),
        active_session_ctrl: Arc::new(Mutex::new(None)),
        next_session_id: Arc::new(AtomicU64::new(1)),
        controls,
        frame_rx,
        cursor_rx,
    };

    let app = Router::new()
        .route("/api/host-info", get(host_info_handler))
        .route("/api/rotate-token", post(rotate_token_handler))
        .route("/api/revoke-device", post(revoke_device_handler))
        .route("/api/revoke-all", post(revoke_all_handler))
        .route("/api/policy", post(policy_handler))
        .route("/api/permissions", post(permissions_handler))
        .route("/api/firewall", post(firewall_handler))
        .route("/api/tailscale", post(tailscale_handler))
        .route("/api/approve", post(approve_handler))
        .route("/api/deny", post(deny_handler))
        .route("/api/disconnect", post(disconnect_handler))
        .route("/api/check", get(auth_check_handler))
        .route("/ws", get(ws_handler))
        .fallback(static_handler)
        .with_state(state.clone());

    let mut bound_listeners = Vec::new();
    let mut bound_ips = HashSet::new();
    for addr in config.bind_addrs.iter().copied() {
        match TcpListener::bind(addr).await {
            Ok(listener) => {
                bound_ips.insert(addr.ip());
                bound_listeners.push(listener);
            }
            Err(e) => eprintln!("[REMOTE.LAPTOP] Bind failed on {addr}: {e}"),
        }
    }
    if bound_listeners.is_empty() {
        eprintln!("[REMOTE.LAPTOP] Fatal: could not bind any address (port may be in use)");
        std::process::exit(1);
    }

    let tab = if config.mode == BindMode::Internet {
        "internet"
    } else {
        "local"
    };
    let host_url = format!("{scheme}://127.0.0.1:{}/host?tab={tab}", config.port);

    println!("====================================================");
    println!("  REMOTE.LAPTOP // PHONE PAIRING GATE (RUST)");
    println!("  SESSION PIN   : {}", config.session_pin);
    println!("  HOST CONSOLE  : {host_url}");
    if config.lan_ips.is_empty() {
        println!("  LOCAL WI-FI   : Not detected (127.0.0.1 active)");
    } else {
        for ip in &config.lan_ips {
            println!("  LOCAL URL     : {scheme}://{ip}:{}/?pin={}", config.port, config.session_pin);
        }
    }
    if config.tailscale_ips.is_empty() {
        println!("  TAILSCALE     : Not detected yet (install/login Tailscale for Internet)");
    } else {
        for ts in &config.tailscale_ips {
            println!("  INTERNET URL  : {scheme}://{ts}:{}/?pin={}&mode=eco", config.port, config.session_pin);
        }
    }
    println!("  AUTH TOKEN    : {} (saved in .env)", config.auth_token);
    println!("====================================================");

    let mut handles = Vec::new();
    for listener in bound_listeners {
        let app_c = app.clone();
        let tls_c = tls.clone();
        handles.push(tokio::spawn(async move {
            serve_listener(listener, app_c, tls_c).await;
        }));
    }

    let watcher_state = state.clone();
    let watcher_app = app.clone();
    let watcher_tls = tls.clone();
    handles.push(tokio::spawn(async move {
        let mut known_ips = bound_ips;
        loop {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let net = detect_network_ips();
            let desired = build_bind_addrs(watcher_state.config.mode, watcher_state.config.port, &net);
            if let Ok(mut guard) = watcher_state.network.write() {
                *guard = net;
            }
            for addr in desired {
                if !known_ips.contains(&addr.ip()) && !known_ips.contains(&IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)) {
                    if let Ok(listener) = TcpListener::bind(addr).await {
                        known_ips.insert(addr.ip());
                        println!("[REMOTE.LAPTOP] Bound new interface: {addr}");
                        let app_c = watcher_app.clone();
                        let tls_c = watcher_tls.clone();
                        tokio::spawn(async move {
                            serve_listener(listener, app_c, tls_c).await;
                        });
                    }
                }
            }
        }
    }));

    if config.open_browser {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &host_url])
            .spawn();
    }

    let _ = tokio::signal::ctrl_c().await;
    for h in handles {
        h.abort();
    }
}
