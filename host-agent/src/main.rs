#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod auth;
mod config;
mod h264;
mod input;
mod protocol;
mod rtc;
mod screen;
mod tls;
mod tray;

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Extension, Query, State};
use axum::http::{header, HeaderMap, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HttpBuilder;
use rand::RngCore;
use rust_embed::RustEmbed;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot, watch};
use tokio_rustls::TlsAcceptor;
use tower::Service;

use crate::audio::{
    apply_laptop_mute, list_audio_outputs, restore_laptop_mute_if_needed, set_default_audio_output,
    spawn_audio_worker, AudioControls, OpusPacket,
};
use crate::auth::verify_token;
use crate::config::{
    build_bind_addrs, check_firewall_rule_exists, check_tailscale_installed, configure_firewall,
    configure_tailscale, detect_network_ips, generate_hex_token_32, generate_pin_6,
    is_tailscale_ipv4, load_config, load_trusted_devices, remote_files_dir, save_env_pin,
    save_env_token, save_trusted_devices, AppConfig, BindMode, NetworkSnapshot, TrustedDevice,
};
use crate::protocol::{decode_client_message, encode_cursor_sync, encode_rtt_pong, ClientMessage};
use crate::screen::{spawn_screen_worker, H264Sample, StreamControls};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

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
    done_rx: Option<oneshot::Receiver<()>>,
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
    https_port: Option<u16>,
    tailscale_dns: Option<String>,
    tls_kind: &'static str,
    host_csrf_token: String,
    auth_token: Arc<RwLock<String>>,
    session_pin: Arc<RwLock<String>>,
    approval_policy: Arc<RwLock<ApprovalPolicy>>,
    permissions: Permissions,
    pending_requests: Arc<RwLock<HashMap<String, PendingRequest>>>,
    trusted_devices: Arc<RwLock<Vec<TrustedDevice>>>,
    connected_client: Arc<RwLock<Option<ConnectedClient>>>,
    network: Arc<RwLock<NetworkSnapshot>>,
    pin_fail_tracker: Arc<Mutex<HashMap<IpAddr, (u32, Instant)>>>,
    session_active: Arc<AtomicBool>,
    input_ws_count: Arc<AtomicUsize>,
    bytes_sent: Arc<AtomicU64>,
    active_session_ctrl: Arc<Mutex<Option<ActiveSession>>>,
    next_session_id: Arc<AtomicU64>,
    session_gen_tx: watch::Sender<u64>,
    controls: StreamControls,
    frame_rx: watch::Receiver<Arc<Vec<u8>>>,
    cursor_rx: watch::Receiver<[u8; 5]>,
    cursor_shape_rx: watch::Receiver<Arc<Vec<u8>>>,
    rtc_video_tx: broadcast::Sender<Arc<H264Sample>>,
    audio_controls: AudioControls,
    audio_tx: broadcast::Sender<Arc<Vec<u8>>>,
    rtc_audio_tx: broadcast::Sender<Arc<OpusPacket>>,
    audio_ws_count: Arc<AtomicUsize>,
    autostart_enabled: Arc<AtomicBool>,
    firewall_ready: Arc<AtomicBool>,
    tailscale_installed: Arc<AtomicBool>,
}

fn cancel_active_session(state: &AppState) -> Option<oneshot::Receiver<()>> {
    let _ = state.session_gen_tx.send_modify(|g| *g = g.wrapping_add(1));
    let (tx, done_rx) = {
        let Ok(mut guard) = state.active_session_ctrl.lock() else {
            return None;
        };
        match guard.as_mut() {
            Some(s) => (s.cancel_tx.take(), s.done_rx.take()),
            None => (None, None),
        }
    };
    if let Some(tx) = tx {
        let _ = tx.send(());
    }
    done_rx
}

async fn cancel_active_session_and_wait(state: &AppState) {
    if let Some(rx) = cancel_active_session(state) {
        let _ = tokio::time::timeout(Duration::from_millis(400), rx).await;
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

fn verify_secret(state: &AppState, provided: &str) -> bool {
    if provided.is_empty() {
        return false;
    }
    let tok = current_token(state);
    let pin = current_pin(state);
    verify_token(&tok, provided) || verify_token(&pin, provided)
}

fn is_loopback_origin(origin: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "http://127.0.0.1",
        "https://127.0.0.1",
        "http://localhost",
        "https://localhost",
        "http://[::1]",
        "https://[::1]",
    ];
    let lower = origin.trim().to_ascii_lowercase();
    for prefix in PREFIXES {
        if let Some(rest) = lower.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with(':') || rest.starts_with('/') {
                return true;
            }
        }
    }
    false
}

fn verify_host_admin_request(
    state: &AppState,
    peer_ip: IpAddr,
    headers: &HeaderMap,
) -> Result<(), Response> {
    if !peer_ip.is_loopback() {
        return Err((StatusCode::FORBIDDEN, "Host API is localhost-only").into_response());
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if sfs.trim().eq_ignore_ascii_case("cross-site") {
            return Err(json_response(
                StatusCode::FORBIDDEN,
                "{\"ok\":false,\"error\":\"Cross-site request blocked\"}".to_string(),
            ));
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if !is_loopback_origin(origin) {
            return Err(json_response(
                StatusCode::FORBIDDEN,
                "{\"ok\":false,\"error\":\"Cross-origin request blocked\"}".to_string(),
            ));
        }
    }
    let csrf = headers
        .get("x-host-csrf")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if csrf.is_empty() || !verify_token(&state.host_csrf_token, csrf) {
        return Err(json_response(
            StatusCode::FORBIDDEN,
            "{\"ok\":false,\"error\":\"Invalid or missing CSRF token\"}".to_string(),
        ));
    }
    Ok(())
}

fn authorize_client_api(
    state: &AppState,
    peer_ip: IpAddr,
    headers: &HeaderMap,
    params: &HashMap<String, String>,
) -> Result<Option<TrustedDevice>, Response> {
    if !check_pin_rate_limit(&state.pin_fail_tracker, peer_ip) {
        return Err(json_response(
            StatusCode::TOO_MANY_REQUESTS,
            "{\"ok\":false,\"error\":\"Too many failed attempts\"}".to_string(),
        ));
    }
    let secret = extract_secret(headers, params);
    let Some(matched_trusted) = verify_secret_or_trusted(state, &secret) else {
        record_pin_failure(&state.pin_fail_tracker, peer_ip);
        return Err(json_response(
            StatusCode::UNAUTHORIZED,
            "{\"ok\":false,\"error\":\"Unauthorized\"}".to_string(),
        ));
    };
    clear_pin_failure(&state.pin_fail_tracker, peer_ip);

    let policy = state
        .approval_policy
        .read()
        .map(|g| *g)
        .unwrap_or(ApprovalPolicy::AutoPin);
    if policy == ApprovalPolicy::ManualGate && matched_trusted.is_none() {
        return Err(json_response(
            StatusCode::FORBIDDEN,
            "{\"ok\":false,\"error\":\"Manual Gate: host approval required on PC\"}".to_string(),
        ));
    }

    if state.session_active.load(Ordering::SeqCst)
        && !is_same_active_device(state, matched_trusted.as_ref(), &secret)
    {
        return Err(json_response(
            StatusCode::CONFLICT,
            "{\"ok\":false,\"error\":\"Single-Session Lock\"}".to_string(),
        ));
    }

    Ok(matched_trusted)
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
    allow_existing: bool,
) -> TrustedDevice {
    let mut resolved_id = if device_id.is_empty() {
        format!("{}{}", random_req_id(), random_req_id())
    } else {
        device_id.to_owned()
    };

    if let Ok(mut guard) = state.trusted_devices.write() {
        if let Some(pos) = guard.iter().position(|d| d.id == resolved_id) {
            if allow_existing {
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
            resolved_id = format!("{}{}", random_req_id(), random_req_id());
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

fn is_same_active_device(
    state: &AppState,
    matched_trusted: Option<&TrustedDevice>,
    provided_secret: &str,
) -> bool {
    let guard = match state.connected_client.read() {
        Ok(g) => g,
        Err(_) => return false,
    };
    let Some(active) = guard.as_ref() else {
        return false;
    };
    matched_trusted
        .map(|d| d.id == active.device_id)
        .unwrap_or(false)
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
    let cookie = format!("rl_auth={token}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly");
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::SET_COOKIE, cookie)
        .body(Body::from(body))
        .unwrap()
}

async fn logout_handler(headers: HeaderMap) -> Response {
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if sfs.trim().eq_ignore_ascii_case("cross-site") {
            return json_response(
                StatusCode::FORBIDDEN,
                "{\"ok\":false,\"error\":\"Cross-site request blocked\"}".to_string(),
            );
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(
            header::SET_COOKIE,
            "rl_auth=; Path=/; Max-Age=0; SameSite=Lax; HttpOnly",
        )
        .body(Body::from("{\"ok\":true}"))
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

const PIN_MAX_FAILS: u32 = 8;
const PIN_FAIL_WINDOW: Duration = Duration::from_secs(60);

fn check_pin_rate_limit(tracker: &Mutex<HashMap<IpAddr, (u32, Instant)>>, ip: IpAddr) -> bool {
    let Ok(mut guard) = tracker.lock() else {
        return true;
    };
    let now = Instant::now();
    if let Some((count, first_at)) = guard.get(&ip).copied() {
        if now.duration_since(first_at) >= PIN_FAIL_WINDOW {
            guard.remove(&ip);
            return true;
        }
        return count < PIN_MAX_FAILS;
    }
    true
}

fn record_pin_failure(tracker: &Mutex<HashMap<IpAddr, (u32, Instant)>>, ip: IpAddr) {
    let Ok(mut guard) = tracker.lock() else {
        return;
    };
    let now = Instant::now();
    if guard.len() > 256 {
        guard.retain(|_, (_, t)| now.duration_since(*t) < PIN_FAIL_WINDOW);
    }
    let entry = guard.entry(ip).or_insert((0, now));
    if now.duration_since(entry.1) >= PIN_FAIL_WINDOW {
        *entry = (1, now);
    } else {
        entry.0 = entry.0.saturating_add(1);
    }
}

fn clear_pin_failure(tracker: &Mutex<HashMap<IpAddr, (u32, Instant)>>, ip: IpAddr) {
    if let Ok(mut guard) = tracker.lock() {
        guard.remove(&ip);
    }
}

fn ice_servers_to_json(urls: &[String]) -> String {
    let mut out = String::from("[");
    let mut first = true;
    for raw in urls {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        // Support turn:user:pass@host:port and turns:user:pass@host:port
        if let Some((scheme, rest)) = entry.split_once(':') {
            if (scheme.eq_ignore_ascii_case("turn") || scheme.eq_ignore_ascii_case("turns"))
                && rest.contains('@')
            {
                if let Some((cred, host_part)) = rest.rsplit_once('@') {
                    let (user, pass) = cred.split_once(':').unwrap_or((cred, ""));
                    let clean_url = format!("{scheme}:{host_part}");
                    out.push_str(&format!(
                        "{{\"urls\":\"{}\",\"username\":\"{}\",\"credential\":\"{}\"}}",
                        json_escape(&clean_url),
                        json_escape(user),
                        json_escape(pass)
                    ));
                    continue;
                }
            }
        }
        out.push_str(&format!("{{\"urls\":\"{}\"}}", json_escape(entry)));
    }
    out.push(']');
    out
}

async fn rtc_config_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    let ice_json = ice_servers_to_json(&state.config.ice_servers);
    json_response(StatusCode::OK, format!("{{\"ice_servers\":{ice_json}}}"))
}

fn json_response(status: StatusCode, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(header::REFERRER_POLICY, "no-referrer")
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
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::X_FRAME_OPTIONS, "DENY")
            .header(header::REFERRER_POLICY, "no-referrer")
            .body(Body::from(file.data))
            .unwrap();
    }

    if let Some(index) = WebAssets::get("index.html") {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::X_FRAME_OPTIONS, "DENY")
            .header(header::REFERRER_POLICY, "no-referrer")
            .body(Body::from(index.data))
            .unwrap();
    }

    StatusCode::NOT_FOUND.into_response()
}

async fn host_info_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !peer_ip.is_loopback() {
        return (StatusCode::FORBIDDEN, "Host API is localhost-only").into_response();
    }

    let force_refresh = params
        .get("refresh")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let (fresh_net, firewall_ready, tailscale_installed) = if force_refresh {
        let net = detect_network_ips();
        if let Ok(mut guard) = state.network.write() {
            *guard = net.clone();
        }
        let port = state.config.port;
        let fw = tokio::task::spawn_blocking(move || check_firewall_rule_exists(port))
            .await
            .unwrap_or(false);
        let ts = tokio::task::spawn_blocking(check_tailscale_installed)
            .await
            .unwrap_or(false);
        state.firewall_ready.store(fw, Ordering::Relaxed);
        state.tailscale_installed.store(ts, Ordering::Relaxed);
        (net, fw, ts)
    } else {
        let net = state
            .network
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        (
            net,
            state.firewall_ready.load(Ordering::Relaxed),
            state.tailscale_installed.load(Ordering::Relaxed),
        )
    };

    let token = current_token(&state);
    let pin = current_pin(&state);
    let policy = state
        .approval_policy
        .read()
        .map(|g| *g)
        .unwrap_or(ApprovalPolicy::AutoPin);
    let usb_json = json_string_array(&fresh_net.usb_ips);
    let lan_json = json_string_array(&fresh_net.lan_ips);
    let ts_json = json_string_array(&fresh_net.tailscale_ips);
    let ipv6_json = json_string_array(&fresh_net.ipv6_ips);
    let public_host_json = state
        .config
        .public_host
        .as_ref()
        .map(|h| format!("\"{}\"", json_escape(h)))
        .unwrap_or_else(|| "null".to_string());
    let ice_servers_json = json_string_array(&state.config.ice_servers);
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

    let https_port_json = state
        .https_port
        .map(|p| p.to_string())
        .unwrap_or_else(|| "null".to_string());
    let ts_dns_json = state
        .tailscale_dns
        .as_ref()
        .map(|d| format!("\"{}\"", json_escape(d)))
        .unwrap_or_else(|| "null".to_string());

    let body = format!(
        "{{\"version\":\"{}\",\"csrf_token\":\"{}\",\"autostart_enabled\":{},\"mode\":\"{}\",\"port\":{},\"https_port\":{},\"tailscale_dns\":{},\"tls_kind\":\"{}\",\"scheme\":\"{}\",\"token\":\"{}\",\"pin\":\"{}\",\"policy\":\"{}\",\"permissions\":{{\"screen\":{},\"mouse\":{},\"keyboard\":{},\"eco\":{},\"awake\":{}}},\"trusted_count\":{},\"trusted_devices\":{},\"firewall_ready\":{},\"tailscale_installed\":{},\"usb_ips\":{},\"lan_ips\":{},\"tailscale_ips\":{},\"ipv6_ips\":{},\"public_host\":{},\"ice_servers\":{},\"active_session\":{},\"connected\":{},\"pending\":{},\"bytes_sent\":{},\"quality\":{},\"max_fps\":{}}}",
        APP_VERSION,
        state.host_csrf_token,
        state.autostart_enabled.load(Ordering::Relaxed),
        state.config.mode.as_str(),
        state.config.port,
        https_port_json,
        ts_dns_json,
        state.tls_kind,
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
        usb_json,
        lan_json,
        ts_json,
        ipv6_json,
        public_host_json,
        ice_servers_json,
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
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
                cancel_active_session_and_wait(&state).await;
            }
        }
    }
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn revoke_all_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
    }
    if let Ok(mut guard) = state.trusted_devices.write() {
        guard.clear();
        save_trusted_devices(&guard);
    }
    if let Ok(mut guard) = state.pending_requests.write() {
        guard.clear();
    }
    cancel_active_session_and_wait(&state).await;
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn policy_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
        let _ = upsert_trusted_device(&state, &dev_id, &dev_name, &ip, true);
    }
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn deny_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
    let (res, fw_ready) = tokio::task::spawn_blocking(move || {
        let res = configure_firewall(enable, port);
        let fw_ready = check_firewall_rule_exists(port);
        (res, fw_ready)
    })
    .await
    .unwrap_or_else(|e| {
        (
            Err(format!("Task error: {e}")),
            state.firewall_ready.load(Ordering::Relaxed),
        )
    });
    state.firewall_ready.store(fw_ready, Ordering::Relaxed);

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

async fn autostart_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
    }
    let enable = match params
        .get("action")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("on" | "enable" | "1" | "true") => true,
        Some("off" | "disable" | "0" | "false") => false,
        _ => {
            return json_response(
                StatusCode::BAD_REQUEST,
                "{\"ok\":false,\"error\":\"Invalid action (use on or off)\"}".to_string(),
            );
        }
    };
    let res = tokio::task::spawn_blocking(move || tray::configure_autostart(enable))
        .await
        .unwrap_or_else(|e| Err(format!("Task error: {e}")));
    match res {
        Ok(msg) => {
            state.autostart_enabled.store(enable, Ordering::Relaxed);
            json_response(
                StatusCode::OK,
                format!(
                    "{{\"ok\":true,\"autostart_enabled\":{},\"message\":\"{}\"}}",
                    enable,
                    json_escape(&msg)
                ),
            )
        }
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "{{\"ok\":false,\"autostart_enabled\":{},\"error\":\"{}\"}}",
                state.autostart_enabled.load(Ordering::Relaxed),
                json_escape(&err)
            ),
        ),
    }
}

fn sanitize_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.len() > 180 {
        return None;
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return None;
    }
    let invalid = [':', '*', '?', '"', '<', '>', '|', ';'];
    if trimmed
        .chars()
        .any(|c| c.is_control() || invalid.contains(&c))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn build_content_disposition(filename: &str) -> String {
    let ascii_fallback: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_control() && c != '"' && c != ';' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::with_capacity(filename.len() * 2);
    for b in filename.as_bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            encoded.push(*b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded}")
}

const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024;

async fn files_list_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }

    let res = tokio::task::spawn_blocking(|| {
        let dir = remote_files_dir();
        let mut items: Vec<(String, u64, u64)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(".upload.part.") {
                    continue;
                }
                let mod_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                items.push((name, meta.len(), mod_ms));
            }
        }
        items.sort_by(|a, b| b.2.cmp(&a.2));
        items.truncate(60);
        (dir.to_string_lossy().into_owned(), items)
    })
    .await;

    match res {
        Ok((dir, items)) => {
            let mut files_json = String::from("[");
            for (i, (name, size, mod_ms)) in items.iter().enumerate() {
                if i > 0 {
                    files_json.push(',');
                }
                files_json.push_str(&format!(
                    "{{\"name\":\"{}\",\"size\":{size},\"modified_ms\":{mod_ms}}}",
                    json_escape(name)
                ));
            }
            files_json.push(']');
            json_response(
                StatusCode::OK,
                format!(
                    "{{\"ok\":true,\"dir\":\"{}\",\"files\":{files_json}}}",
                    json_escape(&dir)
                ),
            )
        }
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&e.to_string())),
        ),
    }
}

async fn files_upload_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
    body: Body,
) -> Response {
    use std::io::Write;

    struct PartFileGuard(Option<std::path::PathBuf>);
    impl PartFileGuard {
        fn disarm(&mut self) {
            self.0 = None;
        }
    }
    impl Drop for PartFileGuard {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                if std::fs::remove_file(&p).is_err() && p.exists() {
                    // On Windows a concurrent spawn_blocking write may briefly hold the handle.
                    std::thread::spawn(move || {
                        for delay_ms in [60u64, 200u64] {
                            std::thread::sleep(Duration::from_millis(delay_ms));
                            if !p.exists() || std::fs::remove_file(&p).is_ok() {
                                break;
                            }
                        }
                    });
                }
            }
        }
    }

    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }

    let raw_name = params
        .get("name")
        .map(String::as_str)
        .or_else(|| headers.get("x-file-name").and_then(|v| v.to_str().ok()))
        .unwrap_or("");
    let Some(clean_name) = sanitize_filename(raw_name) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            "{\"ok\":false,\"error\":\"Nama file tidak valid\"}".to_string(),
        );
    };

    let part_name = format!(".upload.part.{}", random_req_id());
    let init_res = tokio::task::spawn_blocking(move || {
        let dir = remote_files_dir();
        let part_path = dir.join(&part_name);
        let file = std::fs::File::create(&part_path).map_err(|e| e.to_string())?;
        Ok::<(std::path::PathBuf, std::path::PathBuf, std::fs::File), String>((dir, part_path, file))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));

    let (dir, part_path, file) = match init_res {
        Ok(v) => v,
        Err(err) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err)),
            );
        }
    };

    // Declare guard BEFORE file handle so file drops/closes before remove_file on Windows.
    let mut part_guard = PartFileGuard(Some(part_path.clone()));
    let mut file_opt = Some(file);
    let mut total_bytes: usize = 0;
    let mut stream = body.into_data_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(err) => {
                drop(file_opt.take());
                return json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err.to_string())),
                );
            }
        };
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > MAX_UPLOAD_BYTES {
            drop(file_opt.take());
            return json_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "{\"ok\":false,\"error\":\"Ukuran file maksimal 100 MB\"}".to_string(),
            );
        }
        let mut f = file_opt.take().unwrap();
        let write_res = tokio::task::spawn_blocking(move || {
            let res = f.write_all(&chunk).map_err(|e| e.to_string());
            (f, res)
        })
        .await;
        match write_res {
            Ok((f, Ok(()))) => file_opt = Some(f),
            Ok((f, Err(err))) => {
                drop(f);
                return json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err)),
                );
            }
            Err(err) => {
                return json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err.to_string())),
                );
            }
        }
    }

    let finalize_res = tokio::task::spawn_blocking(move || {
        if let Some(mut f) = file_opt {
            f.flush().map_err(|e| e.to_string())?;
        }
        let p = std::path::Path::new(&clean_name);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(&clean_name);
        let ext = p.extension().and_then(|e| e.to_str());
        let mut saved_name: Option<String> = None;
        for n in 0..1000u32 {
            let candidate = if n == 0 {
                clean_name.clone()
            } else {
                match ext {
                    Some(e) if !e.is_empty() => format!("{stem}-{n}.{e}"),
                    _ => format!("{stem}-{n}"),
                }
            };
            let cand_path = dir.join(&candidate);
            match std::fs::hard_link(&part_path, &cand_path) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&part_path);
                    saved_name = Some(candidate);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => {
                    if !cand_path.exists() {
                        match std::fs::rename(&part_path, &cand_path) {
                            Ok(()) => {
                                saved_name = Some(candidate);
                                break;
                            }
                            Err(err) => {
                                let _ = std::fs::remove_file(&part_path);
                                return Err(err.to_string());
                            }
                        }
                    }
                }
            }
        }
        match saved_name {
            Some(name) => Ok::<String, String>(name),
            None => {
                let _ = std::fs::remove_file(&part_path);
                Err("Tidak dapat menentukan nama file unik".to_owned())
            }
        }
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));

    match finalize_res {
        Ok(saved_name) => {
            part_guard.disarm();
            json_response(
                StatusCode::OK,
                format!(
                    "{{\"ok\":true,\"name\":\"{}\",\"size\":{total_bytes}}}",
                    json_escape(&saved_name)
                ),
            )
        }
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err)),
        ),
    }
}

async fn files_download_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    use std::io::Read;

    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }

    let raw_name = params.get("name").map(String::as_str).unwrap_or("");
    let Some(clean_name) = sanitize_filename(raw_name) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            "{\"ok\":false,\"error\":\"Nama file tidak valid\"}".to_string(),
        );
    };

    let dl_name = clean_name.clone();
    let res = tokio::task::spawn_blocking(move || {
        let dir = remote_files_dir();
        let path = dir.join(&clean_name);
        let meta = std::fs::metadata(&path).map_err(|_| "File tidak ditemukan".to_owned())?;
        if !meta.is_file() {
            return Err("Bukan file".to_owned());
        }
        let len = meta.len();
        if len as usize > MAX_UPLOAD_BYTES {
            return Err("File melebihi batas 100 MB".to_owned());
        }
        let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        Ok::<(std::fs::File, u64), String>((file, len))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));

    match res {
        Ok((file, file_len)) => {
            let stream = futures_util::stream::unfold(Some(file), |state| async move {
                let mut f = state?;
                let read_res = tokio::task::spawn_blocking(move || {
                    let mut buf = vec![0u8; 65_536];
                    match f.read(&mut buf) {
                        Ok(0) => Ok((f, None)),
                        Ok(n) => {
                            buf.truncate(n);
                            Ok((f, Some(buf)))
                        }
                        Err(e) => Err(e),
                    }
                })
                .await;
                match read_res {
                    Ok(Ok((f, Some(buf)))) => {
                        Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), Some(f)))
                    }
                    Ok(Ok((_, None))) => None,
                    Ok(Err(e)) => Some((Err(e), None)),
                    Err(e) => Some((Err(std::io::Error::new(std::io::ErrorKind::Other, e)), None)),
                }
            });
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(header::CONTENT_LENGTH, file_len.to_string())
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .header(header::X_FRAME_OPTIONS, "DENY")
                .header(header::REFERRER_POLICY, "no-referrer")
                .header(
                    header::CONTENT_DISPOSITION,
                    build_content_disposition(&dl_name),
                )
                .body(Body::from_stream(stream))
                .unwrap()
        }
        Err(err) => json_response(
            StatusCode::NOT_FOUND,
            format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err)),
        ),
    }
}

async fn clipboard_get_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    if !state.permissions.allow_keyboard.load(Ordering::Relaxed) {
        return json_response(
            StatusCode::FORBIDDEN,
            "{\"ok\":false,\"error\":\"Izin keyboard/clipboard dimatikan di laptop\"}".to_string(),
        );
    }
    let res = tokio::task::spawn_blocking(input::get_clipboard_text)
        .await
        .unwrap_or_else(|e| Err(format!("Task error: {e}")));
    match res {
        Ok(text) => json_response(
            StatusCode::OK,
            format!("{{\"ok\":true,\"text\":\"{}\"}}", json_escape(&text)),
        ),
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err)),
        ),
    }
}

async fn clipboard_set_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
    body: String,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    if !state.permissions.allow_keyboard.load(Ordering::Relaxed) {
        return json_response(
            StatusCode::FORBIDDEN,
            "{\"ok\":false,\"error\":\"Izin keyboard/clipboard dimatikan di laptop\"}".to_string(),
        );
    }
    if body.len() > 65_536 {
        return json_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "{\"ok\":false,\"error\":\"Teks terlalu panjang (maks 64 KB)\"}".to_string(),
        );
    }
    let do_paste = params
        .get("paste")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let wake = state.controls.wake_capture.clone();
    let res = tokio::task::spawn_blocking(move || {
        input::set_clipboard_text(&body)?;
        if do_paste {
            std::thread::sleep(Duration::from_millis(25));
            input::trigger_ctrl_v();
            wake.store(true, Ordering::Relaxed);
        }
        Ok::<(), String>(())
    })
    .await
    .unwrap_or_else(|e| Err(format!("Task error: {e}")));
    match res {
        Ok(()) => json_response(StatusCode::OK, "{\"ok\":true}".to_string()),
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err)),
        ),
    }
}

async fn system_lock_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    if !state.permissions.allow_keyboard.load(Ordering::Relaxed) {
        return json_response(
            StatusCode::FORBIDDEN,
            "{\"ok\":false,\"error\":\"Izin keyboard dimatikan di laptop\"}".to_string(),
        );
    }
    let ok = tokio::task::spawn_blocking(input::lock_workstation)
        .await
        .unwrap_or(false);
    json_response(StatusCode::OK, format!("{{\"ok\":{ok}}}"))
}

async fn tailscale_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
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
    let ts_installed = check_tailscale_installed();
    state.tailscale_installed.store(ts_installed, Ordering::Relaxed);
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
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = verify_host_admin_request(&state, peer_ip, &headers) {
        return resp;
    }

    cancel_active_session_and_wait(&state).await;
    json_response(StatusCode::OK, "{\"ok\":true}".to_string())
}

async fn auth_check_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !check_pin_rate_limit(&state.pin_fail_tracker, peer_ip) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed PIN attempts. Wait 60s.",
        )
            .into_response();
    }
    let secret = extract_secret(&headers, &params);
    let Some(matched_trusted) = verify_secret_or_trusted(&state, &secret) else {
        record_pin_failure(&state.pin_fail_tracker, peer_ip);
        return (StatusCode::UNAUTHORIZED, "Unauthorized: invalid PIN/token").into_response();
    };
    clear_pin_failure(&state.pin_fail_tracker, peer_ip);

    let raw_device_id = sanitize_device_id(params.get("device_id").map(String::as_str));
    let mut eff_device_id = if let Some(ref dev) = matched_trusted {
        dev.id.clone()
    } else {
        raw_device_id
    };

    if state.session_active.load(Ordering::SeqCst)
        && !is_same_active_device(&state, matched_trusted.as_ref(), &secret)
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
    let already_trusted = matched_trusted.is_some();

    if policy == ApprovalPolicy::AutoPin || already_trusted {
        let dev = upsert_trusted_device(
            &state,
            &eff_device_id,
            &device,
            &peer_str,
            matched_trusted.is_some(),
        );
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
                if !eff_device_id.is_empty() && eff_device_id != entry.device_id {
                    return json_response(StatusCode::FORBIDDEN, "{\"status\":\"denied\"}".to_string());
                }
                let bound_id = entry.device_id.clone();
                return match entry.status {
                    PendingStatus::Approved => {
                        let dev = upsert_trusted_device(&state, &bound_id, &device, &peer_str, true);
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
                        format!(
                            "{{\"status\":\"pending\",\"req_id\":\"{}\",\"device_id\":\"{}\"}}",
                            json_escape(req_id),
                            json_escape(&bound_id)
                        ),
                    ),
                };
            }
        }
    }

    // Prevent unauthenticated PIN callers from registering a pending request under an existing trusted device ID
    if eff_device_id.is_empty() {
        eff_device_id = format!("{}{}", random_req_id(), random_req_id());
    } else if let Ok(guard) = state.trusted_devices.read() {
        if guard.iter().any(|d| d.id == eff_device_id) {
            eff_device_id = format!("{}{}", random_req_id(), random_req_id());
        }
    }

    let id = random_req_id();
    let assigned_id = eff_device_id.clone();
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
        format!(
            "{{\"status\":\"pending\",\"req_id\":\"{id}\",\"device_id\":\"{}\"}}",
            json_escape(&assigned_id)
        ),
    )
}

async fn ws_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if !check_pin_rate_limit(&state.pin_fail_tracker, peer_ip) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed PIN attempts. Wait 60s.",
        )
            .into_response();
    }
    let secret = extract_secret(&headers, &params);
    let Some(matched_trusted) = verify_secret_or_trusted(&state, &secret) else {
        record_pin_failure(&state.pin_fail_tracker, peer_ip);
        return (StatusCode::UNAUTHORIZED, "Unauthorized: invalid PIN/token").into_response();
    };
    clear_pin_failure(&state.pin_fail_tracker, peer_ip);

    let raw_device_id = sanitize_device_id(params.get("device_id").map(String::as_str));
    let eff_device_id = if let Some(ref dev) = matched_trusted {
        dev.id.clone()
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
    let already_trusted = matched_trusted.is_some();
    let mut approved_device_id: Option<String> = None;

    if policy == ApprovalPolicy::ManualGate && !already_trusted {
        approved_device_id = params.get("req_id").and_then(|id| {
            state
                .pending_requests
                .write()
                .ok()
                .and_then(|mut guard| {
                    let ok = matches!(guard.get(id).map(|r| r.status), Some(PendingStatus::Approved));
                    if !ok {
                        return None;
                    }
                    let req = guard.get(id)?;
                    if !eff_device_id.is_empty() && eff_device_id != req.device_id {
                        return None;
                    }
                    let dev_id = req.device_id.clone();
                    guard.remove(id);
                    Some(dev_id)
                })
        });
        if approved_device_id.is_none() {
            return (
                StatusCode::FORBIDDEN,
                "Manual Gate: host approval required on PC",
            )
                .into_response();
        }
    }

    let upsert_id = approved_device_id.as_deref().unwrap_or(&eff_device_id);
    let allow_existing = matched_trusted.is_some() || approved_device_id.is_some();
    let trusted = upsert_trusted_device(&state, upsert_id, &device, &peer_str, allow_existing);
    let client = ConnectedClient {
        ip: peer_str,
        device: trusted.device_name,
        device_id: trusted.id,
        device_token: trusted.token,
    };

    let new_session_id = state.next_session_id.fetch_add(1, Ordering::SeqCst);
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = oneshot::channel::<()>();

    // Atomic per-session registration and seamless same-device takeover
    let mut conflict = false;
    let mut old_cancel: Option<oneshot::Sender<()>> = None;
    let mut old_done: Option<oneshot::Receiver<()>> = None;
    {
        let Ok(mut ctrl_guard) = state.active_session_ctrl.lock() else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Session state lock poisoned",
            )
                .into_response();
        };

        if let Some(existing) = ctrl_guard.as_mut() {
            let same_device = matched_trusted
                .as_ref()
                .map(|d| d.id == existing.client.device_id)
                .unwrap_or(false)
                || (!secret.is_empty() && verify_token(&existing.client.device_token, &secret));
            if !same_device {
                conflict = true;
            } else {
                old_cancel = existing.cancel_tx.take();
                old_done = existing.done_rx.take();
                *existing = ActiveSession {
                    id: new_session_id,
                    client: client.clone(),
                    cancel_tx: Some(cancel_tx),
                    done_rx: Some(done_rx),
                };
            }
        } else {
            *ctrl_guard = Some(ActiveSession {
                id: new_session_id,
                client: client.clone(),
                cancel_tx: Some(cancel_tx),
                done_rx: Some(done_rx),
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
    if let Some(rx) = old_done {
        let _ = tokio::time::timeout(Duration::from_millis(350), rx).await;
    }

    let is_wan = match peer_ip {
        IpAddr::V4(v4) => is_tailscale_ipv4(v4),
        IpAddr::V6(_) => false,
    };

    ws.on_upgrade(move |socket| {
        handle_socket(socket, state, new_session_id, cancel_rx, done_tx, is_wan)
    })
}

async fn rtc_offer_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    if !check_pin_rate_limit(&state.pin_fail_tracker, peer_ip) {
        return json_response(
            StatusCode::TOO_MANY_REQUESTS,
            "{\"error\":\"Too many failed PIN attempts. Wait 60s.\"}".to_string(),
        );
    }
    let secret = extract_secret(&headers, &params);
    let Some(matched_trusted) = verify_secret_or_trusted(&state, &secret) else {
        record_pin_failure(&state.pin_fail_tracker, peer_ip);
        return json_response(StatusCode::UNAUTHORIZED, "{\"error\":\"Unauthorized\"}".to_string());
    };
    clear_pin_failure(&state.pin_fail_tracker, peer_ip);

    let raw_device_id = sanitize_device_id(params.get("device_id").map(String::as_str));
    let eff_device_id = if let Some(ref dev) = matched_trusted {
        dev.id.clone()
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
    let already_trusted = matched_trusted.is_some();
    let mut approved_device_id: Option<String> = None;

    if policy == ApprovalPolicy::ManualGate && !already_trusted {
        approved_device_id = params.get("req_id").and_then(|id| {
            state
                .pending_requests
                .write()
                .ok()
                .and_then(|mut guard| {
                    let ok = matches!(guard.get(id).map(|r| r.status), Some(PendingStatus::Approved));
                    if !ok {
                        return None;
                    }
                    let req = guard.get(id)?;
                    if !eff_device_id.is_empty() && eff_device_id != req.device_id {
                        return None;
                    }
                    let dev_id = req.device_id.clone();
                    guard.remove(id);
                    Some(dev_id)
                })
        });
        if approved_device_id.is_none() {
            return json_response(
                StatusCode::FORBIDDEN,
                "{\"error\":\"Manual Gate: host approval required on PC\"}".to_string(),
            );
        }
    }

    if body.is_empty() || body.len() > 65536 {
        return json_response(StatusCode::BAD_REQUEST, "{\"error\":\"Invalid SDP body\"}".to_string());
    }
    let Ok(offer_sdp) = std::str::from_utf8(&body).map(|s| s.to_owned()) else {
        return json_response(StatusCode::BAD_REQUEST, "{\"error\":\"SDP must be UTF-8\"}".to_string());
    };

    let upsert_id = approved_device_id.as_deref().unwrap_or(&eff_device_id);
    let allow_existing = matched_trusted.is_some() || approved_device_id.is_some();
    let trusted = upsert_trusted_device(&state, upsert_id, &device, &peer_str, allow_existing);
    let client = ConnectedClient {
        ip: peer_str,
        device: trusted.device_name,
        device_id: trusted.id,
        device_token: trusted.token,
    };

    let new_session_id = state.next_session_id.fetch_add(1, Ordering::SeqCst);
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let mut conflict = false;
    let mut old_cancel: Option<oneshot::Sender<()>> = None;
    let mut old_done: Option<oneshot::Receiver<()>> = None;
    {
        let Ok(mut ctrl_guard) = state.active_session_ctrl.lock() else {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "{\"error\":\"Session lock poisoned\"}".to_string(),
            );
        };
        if let Some(existing) = ctrl_guard.as_mut() {
            let same_device = matched_trusted
                .as_ref()
                .map(|d| d.id == existing.client.device_id)
                .unwrap_or(false)
                || (!secret.is_empty() && verify_token(&existing.client.device_token, &secret));
            if !same_device {
                conflict = true;
            } else {
                old_cancel = existing.cancel_tx.take();
                old_done = existing.done_rx.take();
                *existing = ActiveSession {
                    id: new_session_id,
                    client: client.clone(),
                    cancel_tx: Some(cancel_tx),
                    done_rx: Some(done_rx),
                };
            }
        } else {
            *ctrl_guard = Some(ActiveSession {
                id: new_session_id,
                client: client.clone(),
                cancel_tx: Some(cancel_tx),
                done_rx: Some(done_rx),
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
        return json_response(
            StatusCode::CONFLICT,
            "{\"error\":\"Single-Session Lock\"}".to_string(),
        );
    }
    if let Some(tx) = old_cancel {
        let _ = tx.send(());
    }
    if let Some(rx) = old_done {
        let _ = tokio::time::timeout(Duration::from_millis(350), rx).await;
    }

    let is_wan = match peer_ip {
        IpAddr::V4(v4) => is_tailscale_ipv4(v4),
        IpAddr::V6(_) => false,
    };

    match rtc::start_rtc_session(
        offer_sdp,
        state.clone(),
        new_session_id,
        cancel_rx,
        done_tx,
        is_wan,
    )
    .await
    {
        Ok((answer_sdp, desktop_w, desktop_h)) => json_response(
            StatusCode::OK,
            format!(
                "{{\"sdp\":\"{}\",\"desktop_w\":{desktop_w},\"desktop_h\":{desktop_h}}}",
                json_escape(&answer_sdp)
            ),
        ),
        Err(err) => {
            if let Ok(mut ctrl) = state.active_session_ctrl.lock() {
                if ctrl.as_ref().map(|s| s.id) == Some(new_session_id) {
                    *ctrl = None;
                    state.session_active.store(false, Ordering::SeqCst);
                }
            }
            json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{{\"error\":\"{}\"}}", json_escape(&err)),
            )
        }
    }
}

async fn input_ws_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    ws.on_upgrade(move |socket| handle_input_socket(socket, state))
}

struct InputWsGuard {
    count: Arc<AtomicUsize>,
}

impl Drop for InputWsGuard {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn handle_input_socket(socket: WebSocket, state: AppState) {
    state.input_ws_count.fetch_add(1, Ordering::SeqCst);
    let _guard = InputWsGuard {
        count: state.input_ws_count.clone(),
    };

    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut cursor_rx = state.cursor_rx.clone();
    let _ = cursor_rx.borrow_and_update();
    let mut cursor_shape_rx = state.cursor_shape_rx.clone();
    {
        let init_shape = cursor_shape_rx.borrow_and_update().clone();
        if !init_shape.is_empty() {
            let _ = ws_tx.send(Message::Binary(init_shape.as_ref().clone())).await;
        }
    }

    let mut last_cursor_push = Instant::now() - Duration::from_secs(1);
    let (init_cx, init_cy) = input::get_cursor_pos();
    let mut pending_cursor: Option<[u8; 5]> = Some(encode_cursor_sync(init_cx, init_cy));
    let mut last_client_msg = Instant::now();
    let mut heartbeat_check = tokio::time::interval(Duration::from_secs(10));
    let mut cursor_flush = tokio::time::interval(Duration::from_millis(12));
    let mut cancel_gen = state.session_gen_tx.subscribe();
    let _ = cancel_gen.borrow_and_update();

    loop {
        tokio::select! {
            biased;
            _ = cancel_gen.changed() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                let _ = ws_tx.close().await;
                break;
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
                                        let (cx, cy) = input::get_cursor_pos();
                                        let pkt = encode_cursor_sync(cx, cy);
                                        if last_cursor_push.elapsed() >= Duration::from_millis(12) {
                                            pending_cursor = None;
                                            if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                                                break;
                                            }
                                            state.bytes_sent.fetch_add(pkt.len() as u64, Ordering::Relaxed);
                                            last_cursor_push = Instant::now();
                                        } else {
                                            pending_cursor = Some(pkt);
                                        }
                                    }
                                }
                                ClientMessage::MouseAbs { x, y } => {
                                    if state.permissions.allow_mouse.load(Ordering::Relaxed) {
                                        input::move_mouse_abs(x, y);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                        let (cx, cy) = input::get_cursor_pos();
                                        let pkt = encode_cursor_sync(cx, cy);
                                        pending_cursor = None;
                                        if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                                            break;
                                        }
                                        state.bytes_sent.fetch_add(pkt.len() as u64, Ordering::Relaxed);
                                        last_cursor_push = Instant::now();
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
                                ClientMessage::RttPing { ts_ms, last_rtt } => {
                                    state.controls.rtt_ms.store(last_rtt, Ordering::Relaxed);
                                    let pong = encode_rtt_pong(ts_ms);
                                    if ws_tx.send(Message::Binary(pong.to_vec())).await.is_err() {
                                        break;
                                    }
                                    state.bytes_sent.fetch_add(pong.len() as u64, Ordering::Relaxed);
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) | Some(Ok(Message::Text(_))) => {
                        last_client_msg = Instant::now();
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let _ = ws_tx.send(Message::Close(frame)).await;
                        let _ = ws_tx.close().await;
                        break;
                    }
                    None | Some(Err(_)) => break,
                }
            }
            res = cursor_shape_rx.changed() => {
                if res.is_ok() {
                    let pkt = cursor_shape_rx.borrow_and_update().clone();
                    if !pkt.is_empty() {
                        let len = pkt.len() as u64;
                        if ws_tx.send(Message::Binary(pkt.as_ref().clone())).await.is_err() {
                            break;
                        }
                        state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    }
                }
            }
            res = cursor_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let pkt = *cursor_rx.borrow_and_update();
                if last_cursor_push.elapsed() >= Duration::from_millis(12) {
                    pending_cursor = None;
                    let len = pkt.len() as u64;
                    if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                        break;
                    }
                    state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    last_cursor_push = Instant::now();
                } else {
                    pending_cursor = Some(pkt);
                }
            }
            _ = cursor_flush.tick(), if pending_cursor.is_some() => {
                if last_cursor_push.elapsed() >= Duration::from_millis(12) {
                    if let Some(pkt) = pending_cursor.take() {
                        let len = pkt.len() as u64;
                        if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                            break;
                        }
                        state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                        last_cursor_push = Instant::now();
                    }
                }
            }
            _ = heartbeat_check.tick() => {
                if last_client_msg.elapsed() >= Duration::from_secs(35) {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                if ws_tx.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
        }
    }
}

struct AudioWsGuard {
    count: Arc<AtomicUsize>,
    controls: AudioControls,
}

impl Drop for AudioWsGuard {
    fn drop(&mut self) {
        if self.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.controls.ws_audio_active.store(false, Ordering::SeqCst);
            if !self.controls.rtc_audio_active.load(Ordering::Relaxed) {
                self.controls.enabled.store(false, Ordering::SeqCst);
                restore_laptop_mute_if_needed(&self.controls);
            }
        }
    }
}

async fn audio_ws_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    ws.on_upgrade(move |socket| handle_audio_socket(socket, state))
}

async fn handle_audio_socket(socket: WebSocket, state: AppState) {
    state.audio_ws_count.fetch_add(1, Ordering::SeqCst);
    state.audio_controls.ws_audio_active.store(true, Ordering::SeqCst);
    state.audio_controls.enabled.store(true, Ordering::SeqCst);
    let _guard = AudioWsGuard {
        count: state.audio_ws_count.clone(),
        controls: state.audio_controls.clone(),
    };

    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut audio_rx = state.audio_tx.subscribe();
    let mut last_client_msg = Instant::now();
    let mut heartbeat_check = tokio::time::interval(Duration::from_secs(10));
    let mut cancel_gen = state.session_gen_tx.subscribe();
    let _ = cancel_gen.borrow_and_update();

    loop {
        tokio::select! {
            biased;
            _ = cancel_gen.changed() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                let _ = ws_tx.close().await;
                break;
            }
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        last_client_msg = Instant::now();
                        if let Some(cmd) = decode_client_message(&bytes) {
                            match cmd {
                                ClientMessage::RttPing { ts_ms, last_rtt } => {
                                    state.controls.rtt_ms.store(last_rtt, Ordering::Relaxed);
                                    let pong = encode_rtt_pong(ts_ms);
                                    if ws_tx.send(Message::Binary(pong.to_vec())).await.is_err() {
                                        break;
                                    }
                                    state.bytes_sent.fetch_add(pong.len() as u64, Ordering::Relaxed);
                                }
                                ClientMessage::AudioConfig(enable) => {
                                    state.audio_controls.enabled.store(enable, Ordering::SeqCst);
                                    if !enable {
                                        restore_laptop_mute_if_needed(&state.audio_controls);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) | Some(Ok(Message::Text(_))) => {
                        last_client_msg = Instant::now();
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let _ = ws_tx.send(Message::Close(frame)).await;
                        let _ = ws_tx.close().await;
                        break;
                    }
                    None | Some(Err(_)) => break,
                }
            }
            _ = heartbeat_check.tick() => {
                if last_client_msg.elapsed() >= Duration::from_secs(35) {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                if ws_tx.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
            res = audio_rx.recv() => {
                match res {
                    Ok(pkt) => {
                        if !state.audio_controls.enabled.load(Ordering::Relaxed) {
                            continue;
                        }
                        let len = pkt.len() as u64;
                        if ws_tx.send(Message::Binary((*pkt).clone())).await.is_err() {
                            break;
                        }
                        state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

async fn build_audio_devices_json(state: &AppState, extra: Option<String>) -> String {
    let devices = tokio::task::spawn_blocking(list_audio_outputs)
        .await
        .unwrap_or_default();
    let phone_active = state.audio_controls.enabled.load(Ordering::Relaxed);
    let mute_laptop = state.audio_controls.mute_laptop.load(Ordering::Relaxed);
    let mut devs_json = String::from("[");
    for (idx, d) in devices.iter().enumerate() {
        if idx > 0 {
            devs_json.push(',');
        }
        devs_json.push_str(&format!(
            "{{\"id\":\"{}\",\"name\":\"{}\",\"is_default\":{}}}",
            json_escape(&d.id),
            json_escape(&d.name),
            d.is_default
        ));
    }
    devs_json.push(']');
    let extra_str = extra.map(|e| format!(",{e}")).unwrap_or_default();
    format!(
        "{{\"phone_active\":{phone_active},\"mute_laptop\":{mute_laptop},\"devices\":{devs_json}{extra_str}}}"
    )
}

async fn audio_devices_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    let body = build_audio_devices_json(&state, None).await;
    json_response(StatusCode::OK, body)
}

async fn audio_select_handler(
    Extension(PeerIp(peer_ip)): Extension<PeerIp>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<AppState>,
) -> Response {
    if let Err(resp) = authorize_client_api(&state, peer_ip, &headers, &params) {
        return resp;
    }
    let target = params
        .get("target")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let mute_param = params.get("mute_laptop").map(|s| s.trim());

    let mut err_msg: Option<String> = None;
    if target == "phone" {
        if let Some(m) = mute_param {
            let want_mute = m == "1" || m.eq_ignore_ascii_case("true");
            state.audio_controls.mute_laptop.store(want_mute, Ordering::SeqCst);
            let ctrl = state.audio_controls.clone();
            let _ = tokio::task::spawn_blocking(move || apply_laptop_mute(&ctrl, want_mute)).await;
        }
        state.audio_controls.enabled.store(true, Ordering::SeqCst);
        if state.controls.rtc_active.load(Ordering::Relaxed) {
            state.audio_controls.rtc_audio_active.store(true, Ordering::SeqCst);
        }
    } else if target == "laptop" {
        state.audio_controls.enabled.store(false, Ordering::SeqCst);
        state.audio_controls.rtc_audio_active.store(false, Ordering::SeqCst);
        let ctrl = state.audio_controls.clone();
        let _ = tokio::task::spawn_blocking(move || restore_laptop_mute_if_needed(&ctrl)).await;
    } else if !target.is_empty() {
        state.audio_controls.enabled.store(false, Ordering::SeqCst);
        state.audio_controls.rtc_audio_active.store(false, Ordering::SeqCst);
        let ctrl = state.audio_controls.clone();
        let _ = tokio::task::spawn_blocking(move || restore_laptop_mute_if_needed(&ctrl)).await;
        let id_owned = target.clone();
        match tokio::task::spawn_blocking(move || set_default_audio_output(&id_owned)).await {
            Ok(Ok(())) => {
                state.audio_controls.reinit.store(true, Ordering::SeqCst);
            }
            Ok(Err(e)) => err_msg = Some(e),
            Err(e) => err_msg = Some(e.to_string()),
        }
    } else if let Some(m) = mute_param {
        let want_mute = m == "1" || m.eq_ignore_ascii_case("true");
        state.audio_controls.mute_laptop.store(want_mute, Ordering::SeqCst);
        let ctrl = state.audio_controls.clone();
        let _ = tokio::task::spawn_blocking(move || apply_laptop_mute(&ctrl, want_mute)).await;
    }

    let extra = match err_msg {
        Some(e) => format!("\"ok\":false,\"error\":\"{}\"", json_escape(&e)),
        None => "\"ok\":true".to_string(),
    };
    let status = if extra.contains("\"ok\":true") {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let body = build_audio_devices_json(&state, Some(extra)).await;
    json_response(status, body)
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    session_id: u64,
    mut cancel_rx: oneshot::Receiver<()>,
    done_tx: oneshot::Sender<()>,
    is_wan: bool,
) {
    struct SessionGuard {
        session_id: u64,
        state: AppState,
        done_tx: Option<oneshot::Sender<()>>,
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
                self.state.controls.use_h264.store(false, Ordering::Release);
                self.state.controls.frame_queued.store(false, Ordering::Release);
                self.state.controls.in_flight_frames.store(0, Ordering::Release);
                self.state.controls.max_client_w.store(0, Ordering::Relaxed);
                self.state.controls.max_client_h.store(0, Ordering::Relaxed);
                self.state.audio_controls.ultra_eco.store(false, Ordering::Relaxed);
                self.state.audio_controls.enabled.store(false, Ordering::SeqCst);
                restore_laptop_mute_if_needed(&self.state.audio_controls);
                input::release_stuck_inputs();
                self.state.session_active.store(false, Ordering::SeqCst);
                if let Ok(mut g) = self.state.connected_client.write() {
                    *g = None;
                }
            }
            if let Some(tx) = self.done_tx.take() {
                let _ = tx.send(());
            }
        }
    }

    let _guard = SessionGuard {
        session_id,
        state: state.clone(),
        done_tx: Some(done_tx),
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
    state.controls.rtc_active.store(false, Ordering::Release);
    state.controls.use_h264.store(false, Ordering::Release);
    state.controls.frame_queued.store(false, Ordering::Release);
    state.controls.in_flight_frames.store(0, Ordering::Release);
    state.controls.force_keyframe.store(true, Ordering::Relaxed);
    state.controls.has_client.store(true, Ordering::SeqCst);

    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut frame_rx = state.frame_rx.clone();
    let mut cursor_rx = state.cursor_rx.clone();
    let mut audio_rx = state.audio_tx.subscribe();
    let _ = frame_rx.borrow_and_update();
    let _ = cursor_rx.borrow_and_update();

    let mut oldest_inflight_at: Option<Instant> = None;
    let mut last_cursor_push = Instant::now() - Duration::from_secs(1);
    let (init_cx, init_cy) = input::get_cursor_pos();
    let mut pending_cursor: Option<[u8; 5]> = Some(encode_cursor_sync(init_cx, init_cy));
    let mut last_client_msg = Instant::now();
    let mut heartbeat_check = tokio::time::interval(Duration::from_secs(10));
    let mut ack_watchdog = tokio::time::interval(Duration::from_millis(100));
    let mut cursor_flush = tokio::time::interval(Duration::from_millis(25));
    let watchdog_limit = if is_wan {
        Duration::from_millis(480)
    } else {
        Duration::from_millis(220)
    };
    let close_reason: String;

    loop {
        tokio::select! {
            biased;
            _ = &mut cancel_rx => {
                close_reason = "taken_over_or_revoked".to_string();
                let _ = ws_tx.send(Message::Close(None)).await;
                let _ = ws_tx.close().await;
                break;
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
                                        let (cx, cy) = input::get_cursor_pos();
                                        let pkt = encode_cursor_sync(cx, cy);
                                        if last_cursor_push.elapsed() >= Duration::from_millis(24) {
                                            pending_cursor = None;
                                            if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                                                close_reason = "mouse_cursor_send_failed".to_string();
                                                break;
                                            }
                                            state.bytes_sent.fetch_add(pkt.len() as u64, Ordering::Relaxed);
                                            last_cursor_push = Instant::now();
                                        } else {
                                            pending_cursor = Some(pkt);
                                        }
                                    }
                                }
                                ClientMessage::MouseAbs { x, y } => {
                                    if state.permissions.allow_mouse.load(Ordering::Relaxed) {
                                        input::move_mouse_abs(x, y);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                        let (cx, cy) = input::get_cursor_pos();
                                        let pkt = encode_cursor_sync(cx, cy);
                                        pending_cursor = None;
                                        if ws_tx.send(Message::Binary(pkt.to_vec())).await.is_err() {
                                            close_reason = "mouse_cursor_send_failed".to_string();
                                            break;
                                        }
                                        state.bytes_sent.fetch_add(pkt.len() as u64, Ordering::Relaxed);
                                        last_cursor_push = Instant::now();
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
                                    state.audio_controls.ultra_eco.store(quality <= 30, Ordering::Relaxed);
                                    let prev_fps = state.controls.max_fps.swap(max_fps, Ordering::Relaxed);
                                    let prev_q = state.controls.quality.swap(quality, Ordering::Relaxed);
                                    if (prev_fps == 0 && max_fps > 0) || prev_q != quality {
                                        oldest_inflight_at = None;
                                        state.controls.frame_queued.store(false, Ordering::Release);
                                        state.controls.in_flight_frames.store(0, Ordering::Release);
                                        state.controls.force_keyframe.store(true, Ordering::Relaxed);
                                    }
                                    if prev_fps != max_fps || prev_q != quality {
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                                ClientMessage::RttPing { ts_ms, last_rtt } => {
                                    state.controls.rtt_ms.store(last_rtt, Ordering::Relaxed);
                                    let pong = encode_rtt_pong(ts_ms);
                                    if ws_tx.send(Message::Binary(pong.to_vec())).await.is_err() {
                                        close_reason = "pong_send_failed".to_string();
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
                                ClientMessage::SetCodec(mode) => {
                                    let h264_on = mode == 1;
                                    let prev = state.controls.use_h264.swap(h264_on, Ordering::SeqCst);
                                    if prev != h264_on {
                                        oldest_inflight_at = None;
                                        state.controls.frame_queued.store(false, Ordering::Release);
                                        state.controls.in_flight_frames.store(0, Ordering::Release);
                                        state.controls.force_keyframe.store(true, Ordering::Relaxed);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                                ClientMessage::AudioConfig(enable) => {
                                    state.audio_controls.enabled.store(enable, Ordering::SeqCst);
                                }
                                ClientMessage::RequestKeyframe => {
                                    state.controls.force_keyframe.store(true, Ordering::Relaxed);
                                    state.controls.wake_capture.store(true, Ordering::Relaxed);
                                }
                                ClientMessage::ViewportHint { max_w, max_h } => {
                                    let pw = state.controls.max_client_w.swap(max_w, Ordering::Relaxed);
                                    let ph = state.controls.max_client_h.swap(max_h, Ordering::Relaxed);
                                    if pw != max_w || ph != max_h {
                                        state.controls.force_keyframe.store(true, Ordering::Relaxed);
                                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) | Some(Ok(Message::Text(_))) => {
                        last_client_msg = Instant::now();
                    }
                    Some(Ok(Message::Close(frame))) => {
                        close_reason = "client_close".to_string();
                        let _ = ws_tx.send(Message::Close(frame)).await;
                        let _ = ws_tx.close().await;
                        break;
                    }
                    None => {
                        close_reason = "ws_stream_eof".to_string();
                        break;
                    }
                    Some(Err(e)) => {
                        close_reason = format!("ws_stream_error: {e}");
                        break;
                    }
                }
            }
            res = cursor_rx.changed() => {
                if res.is_err() {
                    close_reason = "cursor_channel_closed".to_string();
                    break;
                }
                let pkt = *cursor_rx.borrow_and_update();
                if state.input_ws_count.load(Ordering::Relaxed) > 0 {
                    pending_cursor = None;
                } else if last_cursor_push.elapsed() >= Duration::from_millis(24) {
                    pending_cursor = None;
                    let len = pkt.len() as u64;
                    if let Err(e) = ws_tx.send(Message::Binary(pkt.to_vec())).await {
                        close_reason = format!("cursor_send_failed: {e}");
                        break;
                    }
                    state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    last_cursor_push = Instant::now();
                } else {
                    pending_cursor = Some(pkt);
                }
            }
            _ = cursor_flush.tick(), if pending_cursor.is_some() && state.input_ws_count.load(Ordering::Relaxed) == 0 => {
                if last_cursor_push.elapsed() >= Duration::from_millis(24) {
                    if let Some(pkt) = pending_cursor.take() {
                        let len = pkt.len() as u64;
                        if let Err(e) = ws_tx.send(Message::Binary(pkt.to_vec())).await {
                            close_reason = format!("cursor_flush_failed: {e}");
                            break;
                        }
                        state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                        last_cursor_push = Instant::now();
                    }
                }
            }
            _ = ack_watchdog.tick() => {
                if oldest_inflight_at.map(|t| t.elapsed() >= watchdog_limit).unwrap_or(false) {
                    oldest_inflight_at = None;
                    state.controls.frame_queued.store(false, Ordering::Release);
                    state.controls.in_flight_frames.store(0, Ordering::Release);
                    state.controls.wake_capture.store(true, Ordering::Relaxed);
                }
            }
            _ = heartbeat_check.tick() => {
                if last_client_msg.elapsed() >= Duration::from_secs(35) {
                    close_reason = "heartbeat_timeout".to_string();
                    let _ = ws_tx.send(Message::Close(None)).await;
                    let _ = ws_tx.close().await;
                    break;
                }
                if ws_tx.send(Message::Ping(Vec::new())).await.is_err() {
                    close_reason = "ping_send_failed".to_string();
                    break;
                }
            }
            res = frame_rx.changed() => {
                if res.is_err() {
                    close_reason = "frame_channel_closed".to_string();
                    break;
                }
                let pkt = frame_rx.borrow_and_update().clone();
                state.controls.frame_queued.store(false, Ordering::Release);
                if !pkt.is_empty() {
                    let len = pkt.len() as u64;
                    if let Err(e) = ws_tx.send(Message::Binary((*pkt).clone())).await {
                        close_reason = format!("frame_send_failed: {e}");
                        break;
                    }
                    state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    state.controls.in_flight_frames.fetch_add(1, Ordering::AcqRel);
                    if oldest_inflight_at.is_none() {
                        oldest_inflight_at = Some(Instant::now());
                    }
                }
            }
            res = audio_rx.recv(), if state.audio_controls.enabled.load(Ordering::Relaxed) && state.audio_ws_count.load(Ordering::Relaxed) == 0 => {
                if let Ok(pkt) = res {
                    let len = pkt.len() as u64;
                    if ws_tx.send(Message::Binary((*pkt).clone())).await.is_err() {
                        close_reason = "audio_send_failed".to_string();
                        break;
                    }
                    state.bytes_sent.fetch_add(len, Ordering::Relaxed);
                }
            }
        }
    }
    println!("[WS] closed #{session_id}: {close_reason}");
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

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    std::panic::set_hook(Box::new(|info| {
        config::append_app_log(&format!("PANIC: {info}"));
    }));
    input::enable_dpi_awareness();
    let config = Arc::new(load_config());
    config::append_app_log(&format!(
        "Starting REMOTE.LAPTOP v{APP_VERSION} (mode={}, port={}, data_dir={})",
        config.mode.as_str(),
        config.port,
        config::app_data_dir().display()
    ));
    let no_single = std::env::var("NO_SINGLE_INSTANCE")
        .map(|v| v == "1")
        .unwrap_or(false);
    let _instance_guard = if no_single {
        None
    } else {
        match tray::acquire_single_instance(config.port) {
            Some(guard) => Some(guard),
            None => {
                config::append_app_log(&format!(
                    "Instance already running on port {}; opening Host Console.",
                    config.port
                ));
                if config.open_browser {
                    let url = format!("http://127.0.0.1:{}/host", config.port);
                    tray::open_url_in_browser(&url);
                }
                return;
            }
        }
    };
    let autostart_enabled = Arc::new(AtomicBool::new(tray::check_autostart_enabled()));
    let firewall_ready = Arc::new(AtomicBool::new(check_firewall_rule_exists(config.port)));
    let tailscale_installed = Arc::new(AtomicBool::new(check_tailscale_installed()));
    let controls = StreamControls::new(config.default_quality, config.max_fps);
    let permissions = Permissions {
        allow_screen: controls.allow_screen.clone(),
        allow_mouse: Arc::new(AtomicBool::new(true)),
        allow_keyboard: Arc::new(AtomicBool::new(true)),
        force_eco: controls.force_eco.clone(),
        keep_awake: controls.keep_awake_always.clone(),
    };
    let screen_ch = spawn_screen_worker(controls.clone());
    let audio_controls = AudioControls::new();
    let (audio_tx, rtc_audio_tx) = spawn_audio_worker(audio_controls.clone());

    let auto_tls = tls::init_auto_tls(
        config.port,
        config.tls_cert.as_deref(),
        config.tls_key.as_deref(),
        &config.usb_ips,
        &config.lan_ips,
        &config.tailscale_ips,
        &config.ipv6_ips,
    );
    let scheme: &'static str = "http";
    let https_port = auto_tls.as_ref().map(|t| t.https_port);
    let tailscale_dns = auto_tls.as_ref().and_then(|t| t.tailscale_dns.clone());
    let tls_acceptor = auto_tls.as_ref().map(|t| t.acceptor.clone());
    let tls_kind = auto_tls.as_ref().map(|t| t.cert_kind).unwrap_or("off");

    let initial_net = NetworkSnapshot {
        usb_ips: config.usb_ips.clone(),
        lan_ips: config.lan_ips.clone(),
        tailscale_ips: config.tailscale_ips.clone(),
        ipv6_ips: config.ipv6_ips.clone(),
    };

    let state = AppState {
        config: config.clone(),
        scheme,
        https_port,
        tailscale_dns: tailscale_dns.clone(),
        tls_kind,
        host_csrf_token: generate_hex_token_32(),
        auth_token: Arc::new(RwLock::new(config.auth_token.clone())),
        session_pin: Arc::new(RwLock::new(config.session_pin.clone())),
        approval_policy: Arc::new(RwLock::new(ApprovalPolicy::AutoPin)),
        permissions,
        pending_requests: Arc::new(RwLock::new(HashMap::new())),
        trusted_devices: Arc::new(RwLock::new(load_trusted_devices())),
        connected_client: Arc::new(RwLock::new(None)),
        network: Arc::new(RwLock::new(initial_net.clone())),
        pin_fail_tracker: Arc::new(Mutex::new(HashMap::new())),
        session_active: Arc::new(AtomicBool::new(false)),
        input_ws_count: Arc::new(AtomicUsize::new(0)),
        bytes_sent: Arc::new(AtomicU64::new(0)),
        active_session_ctrl: Arc::new(Mutex::new(None)),
        next_session_id: Arc::new(AtomicU64::new(1)),
        session_gen_tx: watch::channel(0u64).0,
        controls,
        frame_rx: screen_ch.frame_rx,
        cursor_rx: screen_ch.cursor_rx,
        cursor_shape_rx: screen_ch.cursor_shape_rx,
        rtc_video_tx: screen_ch.rtc_video_tx,
        audio_controls,
        audio_tx,
        rtc_audio_tx,
        audio_ws_count: Arc::new(AtomicUsize::new(0)),
        autostart_enabled,
        firewall_ready,
        tailscale_installed,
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
        .route("/api/autostart", post(autostart_handler))
        .route("/api/clipboard", get(clipboard_get_handler).post(clipboard_set_handler))
        .route("/api/files/list", get(files_list_handler))
        .route("/api/files/download", get(files_download_handler))
        .route(
            "/api/files/upload",
            post(files_upload_handler).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/system/lock", post(system_lock_handler))
        .route("/api/approve", post(approve_handler))
        .route("/api/deny", post(deny_handler))
        .route("/api/disconnect", post(disconnect_handler))
        .route("/api/logout", post(logout_handler))
        .route("/api/check", get(auth_check_handler))
        .route("/api/audio/devices", get(audio_devices_handler))
        .route("/api/audio/select", post(audio_select_handler))
        .route("/api/rtc/offer", post(rtc_offer_handler))
        .route("/api/rtc/config", get(rtc_config_handler))
        .route("/ws", get(ws_handler))
        .route("/ws-input", get(input_ws_handler))
        .route("/ws-audio", get(audio_ws_handler))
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

    let mut bound_https_listeners = Vec::new();
    if let (Some(hp), Some(_)) = (https_port, tls_acceptor.as_ref()) {
        for addr in build_bind_addrs(config.mode, hp, &initial_net) {
            if let Ok(listener) = TcpListener::bind(addr).await {
                bound_https_listeners.push(listener);
            }
        }
    }

    let tab = if config.mode == BindMode::Internet {
        "internet"
    } else {
        "local"
    };
    let host_url = format!("{scheme}://127.0.0.1:{}/host?tab={tab}", config.port);

    println!("====================================================");
    println!("  REMOTE.LAPTOP v{APP_VERSION} // PHONE PAIRING GATE (RUST)");
    println!("  SESSION PIN   : {}", config.session_pin);
    println!("  HOST CONSOLE  : {host_url}");
    for ip in &config.usb_ips {
        println!("  USB URL       : {scheme}://{ip}:{}/?pin={}", config.port, config.session_pin);
    }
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
            println!("  INTERNET URL  : {scheme}://{ts}:{}/?pin={}", config.port, config.session_pin);
        }
    }
    if let Some(hp) = https_port {
        if let Some(ref dns) = tailscale_dns {
            println!("  HTTPS H.264   : https://{dns}:{hp}/?pin={} ({tls_kind})", config.session_pin);
        } else if let Some(ip) = config.lan_ips.first() {
            println!("  HTTPS H.264   : https://{ip}:{hp}/?pin={} ({tls_kind})", config.session_pin);
        }
    }
    println!("  AUTH TOKEN    : {} (saved in .env)", config.auth_token);
    println!("====================================================");

    let mut handles = Vec::new();
    for listener in bound_listeners {
        let app_c = app.clone();
        handles.push(tokio::spawn(async move {
            serve_listener(listener, app_c, None).await;
        }));
    }
    for listener in bound_https_listeners {
        let app_c = app.clone();
        let tls_c = tls_acceptor.clone();
        handles.push(tokio::spawn(async move {
            serve_listener(listener, app_c, tls_c).await;
        }));
    }

    let watcher_state = state.clone();
    let watcher_app = app.clone();
    let watcher_tls = tls_acceptor.clone();
    handles.push(tokio::spawn(async move {
        let mut known_ips = bound_ips;
        loop {
            tokio::time::sleep(Duration::from_secs(12)).await;
            if watcher_state.session_active.load(Ordering::Relaxed) {
                continue;
            }
            let Ok(net) = tokio::task::spawn_blocking(detect_network_ips).await else {
                continue;
            };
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
                        tokio::spawn(async move {
                            serve_listener(listener, app_c, None).await;
                        });
                        if let (Some(hp), Some(ref tls_c)) = (https_port, watcher_tls.as_ref()) {
                            let https_addr = std::net::SocketAddr::new(addr.ip(), hp);
                            if let Ok(h_listener) = TcpListener::bind(https_addr).await {
                                let app_h = watcher_app.clone();
                                let tls_h = Some(TlsAcceptor::clone(tls_c));
                                tokio::spawn(async move {
                                    serve_listener(h_listener, app_h, tls_h).await;
                                });
                            }
                        }
                    }
                }
            }
        }
    }));

    if config.tray_mode && config.open_browser {
        tray::hide_console_window();
    }

    // Optional IPv6 global/dual-stack listeners (HTTP + HTTPS) for direct ISP IPv6 access
    if let Ok(v6_listener) = TcpListener::bind(std::net::SocketAddr::new(
        IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
        config.port,
    ))
    .await
    {
        let app_v6 = app.clone();
        handles.push(tokio::spawn(async move {
            serve_listener(v6_listener, app_v6, None).await;
        }));
    }
    if let (Some(hp), Some(ref tls_c)) = (https_port, tls_acceptor.as_ref()) {
        if let Ok(v6_https_listener) = TcpListener::bind(std::net::SocketAddr::new(
            IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
            hp,
        ))
        .await
        {
            let app_v6h = app.clone();
            let tls_v6h = Some(TlsAcceptor::clone(tls_c));
            handles.push(tokio::spawn(async move {
                serve_listener(v6_https_listener, app_v6h, tls_v6h).await;
            }));
        }
    }

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let disable_tray = std::env::var("NO_TRAY").map(|v| v == "1").unwrap_or(false);
    let tray_active = !disable_tray && config.tray_mode;
    if tray_active {
        let tray_state = state.clone();
        let pairing_url_fn: Arc<dyn Fn() -> String + Send + Sync> = Arc::new(move || {
            let pin = current_pin(&tray_state);
            let port = tray_state.config.port;
            if let Ok(net) = tray_state.network.read() {
                if let (Some(hp), Some(ref dns)) = (tray_state.https_port, tray_state.tailscale_dns.as_ref()) {
                    if tray_state.tls_kind == "tailscale-letsencrypt" {
                        return format!("https://{dns}:{hp}/?pin={pin}");
                    }
                }
                if let Some(ip) = net.lan_ips.first() {
                    return format!("http://{ip}:{port}/?pin={pin}");
                }
                if let Some(ts) = net.tailscale_ips.first() {
                    return format!("http://{ts}:{port}/?pin={pin}");
                }
            }
            format!("http://127.0.0.1:{port}/?pin={pin}")
        });
        let conn_state = state.clone();
        let connected_summary_fn: Arc<dyn Fn() -> Option<String> + Send + Sync> = Arc::new(move || {
            if !conn_state.session_active.load(Ordering::SeqCst) {
                return None;
            }
            conn_state
                .connected_client
                .read()
                .ok()
                .and_then(|g| g.as_ref().map(|c| c.device.clone()))
        });
        tray::spawn_tray_icon(
            host_url.clone(),
            pairing_url_fn,
            connected_summary_fn,
            state.permissions.keep_awake.clone(),
            state.autostart_enabled.clone(),
            APP_VERSION,
            shutdown_tx,
        );
    } else {
        drop(shutdown_tx);
    }

    if config.open_browser {
        tray::open_url_in_browser(&host_url);
    }

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = &mut shutdown_rx, if tray_active => {}
    }
    restore_laptop_mute_if_needed(&state.audio_controls);
    for h in handles {
        h.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pin_rate_limiter() {
        let tracker = Mutex::new(HashMap::new());
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        assert!(check_pin_rate_limit(&tracker, ip));
        for _ in 0..PIN_MAX_FAILS {
            record_pin_failure(&tracker, ip);
        }
        assert!(!check_pin_rate_limit(&tracker, ip));
        let other: IpAddr = "203.0.113.11".parse().unwrap();
        assert!(check_pin_rate_limit(&tracker, other));
        clear_pin_failure(&tracker, ip);
        assert!(check_pin_rate_limit(&tracker, ip));
    }

    #[test]
    fn test_sanitize_filename_blocks_traversal() {
        assert_eq!(sanitize_filename("report.pdf").as_deref(), Some("report.pdf"));
        assert_eq!(
            sanitize_filename("Laporan (Final) 2026.pdf").as_deref(),
            Some("Laporan (Final) 2026.pdf")
        );
        assert_eq!(
            sanitize_filename("foto_日本語.png").as_deref(),
            Some("foto_日本語.png")
        );
        assert_eq!(sanitize_filename("../evil.txt"), None);
        assert_eq!(sanitize_filename("sub\\file.txt"), None);
        assert_eq!(sanitize_filename("sub/file.txt"), None);
        assert_eq!(sanitize_filename("bad;name.txt"), None);
        assert_eq!(sanitize_filename(".."), None);
        assert_eq!(sanitize_filename("C:secret.txt"), None);
        assert_eq!(sanitize_filename("  "), None);
    }

    #[test]
    fn test_build_content_disposition_rfc5987() {
        let simple = build_content_disposition("report.pdf");
        assert_eq!(
            simple,
            "attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf"
        );
        let spaced = build_content_disposition("Laporan (Final) 2026.pdf");
        assert!(spaced.starts_with("attachment; filename=\"Laporan (Final) 2026.pdf\"; "));
        assert!(spaced.contains("filename*=UTF-8''Laporan%20%28Final%29%202026.pdf"));

        let utf8 = build_content_disposition("foto_日本語.png");
        assert!(utf8.starts_with("attachment; filename=\"foto____.png\"; "));
        assert!(utf8.contains("filename*=UTF-8''foto_%E6%97%A5%E6%9C%AC%E8%AA%9E.png"));
    }
}
