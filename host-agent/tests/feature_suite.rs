use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TEST_PORT: u16 = 18089;
const TEST_UDP_PORT: u16 = 18090;
const TEST_DEV_A: &str = "test-suite-dev-a";
const TEST_DEV_B: &str = "test-suite-dev-b";
const TEST_FILE_NAME: &str = "rl-feature-suite-test.bin";

struct HttpResp {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResp {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn decode_chunked(mut src: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = src.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let len_line = std::str::from_utf8(&src[..pos]).unwrap_or("0");
        let len_hex = len_line.split(';').next().unwrap_or("0").trim();
        let Ok(chunk_len) = usize::from_str_radix(len_hex, 16) else {
            break;
        };
        if chunk_len == 0 {
            break;
        }
        src = &src[pos + 2..];
        if src.len() < chunk_len {
            out.extend_from_slice(src);
            break;
        }
        out.extend_from_slice(&src[..chunk_len]);
        src = &src[chunk_len..];
        if src.starts_with(b"\r\n") {
            src = &src[2..];
        }
    }
    out
}

fn http_req(
    method: &str,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<HttpResp, String> {
    let addr = format!("127.0.0.1:{TEST_PORT}");
    let mut stream = TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_secs(2))
        .map_err(|e| format!("connect: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let mut req = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{TEST_PORT}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    if !body.is_empty() {
        stream.write_all(body).map_err(|e| e.to_string())?;
    }
    stream.flush().map_err(|e| e.to_string())?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("Invalid HTTP response (no header terminator)".to_owned());
    };
    let hdr_text = String::from_utf8_lossy(&raw[..hdr_end]);
    let mut lines = hdr_text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut resp_headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            resp_headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let body_slice = &raw[hdr_end + 4..];
    let resp_body = if resp_headers
        .get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
    {
        decode_chunked(body_slice)
    } else {
        body_slice.to_vec()
    };

    Ok(HttpResp {
        status,
        headers: resp_headers,
        body: resp_body,
    })
}

fn json_str_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = json.find(&needle)? + needle.len();
    let rest = &json[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn shared_test_file_path_for(name: &str) -> Option<PathBuf> {
    let profile = std::env::var("USERPROFILE").ok()?;
    Some(
        PathBuf::from(profile)
            .join("Downloads")
            .join("RemoteLaptop")
            .join(name),
    )
}

fn shared_test_file_path() -> Option<PathBuf> {
    shared_test_file_path_for(TEST_FILE_NAME)
}

struct ServerGuard {
    child: Child,
    csrf_token: String,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let hdr = [("X-Host-Csrf", self.csrf_token.as_str())];
        let _ = http_req("POST", "/api/disconnect", &hdr, &[]);
        let _ = http_req("POST", "/api/policy?policy=auto", &hdr, &[]);
        let _ = http_req(
            "POST",
            "/api/permissions?screen=1&mouse=1&keyboard=1&eco=0&awake=1",
            &hdr,
            &[],
        );
        let _ = http_req(
            "POST",
            &format!("/api/revoke-device?id={TEST_DEV_A}"),
            &hdr,
            &[],
        );
        let _ = http_req(
            "POST",
            &format!("/api/revoke-device?id={TEST_DEV_B}"),
            &hdr,
            &[],
        );
        if let Some(p) = shared_test_file_path() {
            let _ = std::fs::remove_file(p);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn build_sdp_offer() -> String {
    [
        "v=0",
        "o=- 4611731400430051336 2 IN IP4 127.0.0.1",
        "s=-",
        "t=0 0",
        "a=group:BUNDLE 0 1 2",
        "a=msid-semantic: WMS",
        "m=video 9 UDP/TLS/RTP/SAVPF 96",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:abcd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle",
        "a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF",
        "a=setup:actpass",
        "a=mid:0",
        "a=recvonly",
        "a=rtcp-mux",
        "a=rtcp-rsize",
        "a=extmap:1 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
        "a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay",
        "a=extmap:3 http://www.webrtc.org/experiments/rtp-hdrext/color-space",
        "a=rtpmap:96 H264/90000",
        "a=rtcp-fb:96 nack",
        "a=rtcp-fb:96 nack pli",
        "a=rtcp-fb:96 goog-remb",
        "a=rtcp-fb:96 transport-cc",
        "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
        "m=audio 9 UDP/TLS/RTP/SAVPF 111",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:abcd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle",
        "a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF",
        "a=setup:actpass",
        "a=mid:1",
        "a=recvonly",
        "a=rtcp-mux",
        "a=rtpmap:111 opus/48000/2",
        "a=fmtp:111 minptime=10;useinbandfec=1",
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel",
        "c=IN IP4 0.0.0.0",
        "a=ice-ufrag:abcd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle",
        "a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF",
        "a=setup:actpass",
        "a=mid:2",
        "a=sctp-port:5000",
        "a=max-message-size:262144",
        "",
    ]
    .join("\r\n")
}

#[test]
fn test_all_app_features_end_to_end() {
    let bin = env!("CARGO_BIN_EXE_remote-laptop");
    let child = Command::new(bin)
        .env("PORT", TEST_PORT.to_string())
        .env("NO_OPEN_BROWSER", "1")
        .env("NO_TRAY", "1")
        .env("NO_SINGLE_INSTANCE", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn remote-laptop test server");
    let mut guard = ServerGuard {
        child,
        csrf_token: String::new(),
    };

    // Wait for server startup
    let start = Instant::now();
    let info_body = loop {
        if let Ok(r) = http_req("GET", "/api/host-info", &[], &[]) {
            if r.status == 200 {
                break r.text();
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "test server did not become ready on port {TEST_PORT}"
        );
        std::thread::sleep(Duration::from_millis(250));
    };

    let version = json_str_field(&info_body, "version").expect("version field");
    let pin = json_str_field(&info_body, "pin").expect("pin field");
    let csrf_token = json_str_field(&info_body, "csrf_token").expect("csrf_token field");
    assert!(!csrf_token.is_empty(), "csrf_token must not be empty");
    guard.csrf_token = csrf_token.clone();
    let csrf_hdr = [("X-Host-Csrf", csrf_token.as_str())];
    assert_eq!(version, env!("CARGO_PKG_VERSION"));

    // 1. Static UI, Host Console & Security Headers
    let root = http_req("GET", "/", &[], &[]).expect("GET /");
    assert_eq!(root.status, 200);
    assert!(root.text().contains("<div id=\"app\"></div>"));
    assert_eq!(
        root.headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
    assert_eq!(
        root.headers.get("x-frame-options").map(String::as_str),
        Some("DENY")
    );
    let host_html = http_req("GET", "/host", &[], &[]).expect("GET /host");
    assert_eq!(host_html.status, 200);
    println!("[PASS] 1/7 Static UI, Host Console & Security Headers (v{version})");

    // 2. Auth, PIN, Trusted Token, HttpOnly Cookie & Logout
    let bad = http_req("GET", "/api/check?token=000000&device_id=bad-dev", &[], &[])
        .expect("bad auth");
    assert_eq!(bad.status, 401);
    let ok_auth = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=SuitePhone&device_id={TEST_DEV_A}"),
        &[],
        &[],
    )
    .expect("valid auth");
    assert_eq!(ok_auth.status, 200);
    let set_cookie = ok_auth
        .headers
        .get("set-cookie")
        .map(String::as_str)
        .expect("Set-Cookie header");
    assert!(
        set_cookie.contains("HttpOnly"),
        "expected HttpOnly in Set-Cookie: {set_cookie}"
    );
    assert_eq!(
        ok_auth.headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
    let dev_token = json_str_field(&ok_auth.text(), "token").expect("trusted device token");
    let cookie_hdr = format!("rl_auth={dev_token}");
    let cookie_check = http_req(
        "GET",
        &format!("/api/check?device_id={TEST_DEV_A}"),
        &[("Cookie", &cookie_hdr)],
        &[],
    )
    .expect("cookie auth");
    assert_eq!(cookie_check.status, 200);
    let logout_resp = http_req("POST", "/api/logout", &[], &[]).expect("POST /api/logout");
    assert_eq!(logout_resp.status, 200);
    let logout_cookie = logout_resp
        .headers
        .get("set-cookie")
        .map(String::as_str)
        .expect("logout Set-Cookie");
    assert!(logout_cookie.contains("Max-Age=0"), "logout must expire cookie: {logout_cookie}");
    assert!(logout_cookie.contains("HttpOnly"), "logout cookie must include HttpOnly: {logout_cookie}");
    println!("[PASS] 2/7 Auth, PIN, Trusted Token, HttpOnly Cookie & Logout");

    // 3. CSRF Block, Permissions & Manual Gate Approve/Deny + Anti-Spoofing
    // Admin POST without X-Host-Csrf must be blocked
    assert_eq!(
        http_req("POST", "/api/policy?policy=manual", &[], &[])
            .unwrap()
            .status,
        403
    );
    // Admin POST with cross-origin Origin header must be blocked even with valid CSRF token
    assert_eq!(
        http_req(
            "POST",
            "/api/policy?policy=manual",
            &[("X-Host-Csrf", csrf_token.as_str()), ("Origin", "https://evil.example")],
            &[],
        )
        .unwrap()
        .status,
        403
    );
    assert_eq!(
        http_req("POST", "/api/policy?policy=manual", &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    // ManualGate must block raw PIN on non-WS endpoints
    assert_eq!(
        http_req("GET", &format!("/api/clipboard?token={pin}"), &[], &[])
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        http_req("GET", &format!("/api/files/list?token={pin}"), &[], &[])
            .unwrap()
            .status,
        403
    );
    // Spoofing trusted device_id={TEST_DEV_A} with only raw PIN must NOT bypass ManualGate
    let spoof_gate = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=Spoof&device_id={TEST_DEV_A}"),
        &[],
        &[],
    )
    .expect("spoof gate check");
    assert_eq!(spoof_gate.status, 202);
    let pending = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=GateTest&device_id={TEST_DEV_B}"),
        &[],
        &[],
    )
    .expect("manual gate pending");
    assert_eq!(pending.status, 202);
    let req_id = json_str_field(&pending.text(), "req_id").expect("req_id");
    assert_eq!(
        http_req("POST", &format!("/api/deny?id={req_id}"), &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    let denied = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=GateTest&device_id={TEST_DEV_B}&req_id={req_id}"),
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(denied.status, 403);
    assert_eq!(
        http_req("POST", "/api/policy?policy=auto", &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    assert_eq!(
        http_req(
            "POST",
            "/api/permissions?screen=1&mouse=1&keyboard=0",
            &csrf_hdr,
            &[]
        )
        .unwrap()
        .status,
        200
    );
    assert_eq!(
        http_req("GET", &format!("/api/clipboard?token={pin}"), &[], &[])
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        http_req("POST", "/api/permissions?keyboard=1", &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    println!("[PASS] 3/7 CSRF, Permissions & Manual Gate Approve/Deny + Anti-Spoofing");

    // 4. WebRTC H.264 + Opus + DataChannel, UDP Takeover & Single-Session Lock
    let sdp = build_sdp_offer();
    let offer_a = format!("/api/rtc/offer?token={dev_token}&device=SuiteA&device_id={TEST_DEV_A}");
    let rtc1 = http_req("POST", &offer_a, &[("Content-Type", "application/sdp")], sdp.as_bytes())
        .expect("rtc offer 1");
    assert_eq!(rtc1.status, 200);
    let ans1 = rtc1.text();
    assert!(ans1.contains("H264/90000"));
    assert!(ans1.contains("opus/48000/2"));
    assert!(ans1.contains("playout-delay"));
    assert!(ans1.contains("color-space"));
    assert!(
        ans1.contains(&format!(" {TEST_UDP_PORT} ")),
        "expected UDP port {TEST_UDP_PORT} in SDP answer 1"
    );

    // Immediate same-device takeover with trusted dev_token must synchronously rebind UDP 18090
    let rtc2 = http_req("POST", &offer_a, &[("Content-Type", "application/sdp")], sdp.as_bytes())
        .expect("rtc takeover 2");
    assert_eq!(rtc2.status, 200);
    assert!(
        rtc2.text().contains(&format!(" {TEST_UDP_PORT} ")),
        "expected UDP port {TEST_UDP_PORT} preserved after takeover"
    );

    // Spoofing active device_id with raw PIN must be rejected (409)
    let offer_spoof = format!("/api/rtc/offer?token={pin}&device=SpoofA&device_id={TEST_DEV_A}");
    assert_eq!(
        http_req("POST", &offer_spoof, &[("Content-Type", "application/sdp")], sdp.as_bytes())
            .expect("rtc spoof check")
            .status,
        409
    );

    // Single-Session Lock rejects a different device while active (both RTC and action API)
    let offer_b = format!("/api/rtc/offer?token={pin}&device=SuiteB&device_id={TEST_DEV_B}");
    let rtc_lock = http_req("POST", &offer_b, &[("Content-Type", "application/sdp")], sdp.as_bytes())
        .expect("rtc lock check");
    assert_eq!(rtc_lock.status, 409);
    assert_eq!(
        http_req("GET", &format!("/api/clipboard?token={pin}"), &[], &[])
            .unwrap()
            .status,
        409
    );
    assert_eq!(
        http_req("GET", &format!("/api/clipboard?token={dev_token}"), &[], &[])
            .unwrap()
            .status,
        200
    );

    // PIN rotation is locked while a phone is connected
    assert_eq!(
        http_req("POST", "/api/rotate-token", &csrf_hdr, &[])
            .unwrap()
            .status,
        409
    );
    assert_eq!(
        http_req("POST", "/api/disconnect", &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    println!("[PASS] 4/7 WebRTC Video/Audio/DC, UDP Takeover, Session Lock & PIN Lock");

    // 5. Audio Device Listing & Routing Toggle
    let devs = http_req(
        "GET",
        &format!("/api/audio/devices?token={pin}"),
        &[],
        &[],
    )
    .expect("audio devices");
    assert_eq!(devs.status, 200);
    assert!(devs.text().contains("\"devices\":["));
    assert_eq!(
        http_req(
            "POST",
            &format!("/api/audio/select?token={pin}&target=phone"),
            &[],
            &[]
        )
        .unwrap()
        .status,
        200
    );
    assert_eq!(
        http_req(
            "POST",
            &format!("/api/audio/select?token={pin}&target=laptop"),
            &[],
            &[]
        )
        .unwrap()
        .status,
        200
    );
    println!("[PASS] 5/7 Audio Device Listing & Phone/Laptop Routing");

    // 6. 2-Way Clipboard API (save & restore user's clipboard)
    let prev_clip = http_req("GET", &format!("/api/clipboard?token={pin}"), &[], &[])
        .ok()
        .and_then(|r| if r.status == 200 { json_str_field(&r.text(), "text") } else { None });
    let test_clip = "REMOTE_LAPTOP_SUITE_OK_123";
    let set_clip = http_req(
        "POST",
        &format!("/api/clipboard?token={pin}"),
        &[("Content-Type", "text/plain; charset=utf-8")],
        test_clip.as_bytes(),
    )
    .expect("set clipboard");
    assert_eq!(set_clip.status, 200);
    let get_clip = http_req("GET", &format!("/api/clipboard?token={pin}"), &[], &[])
        .expect("get clipboard");
    assert_eq!(get_clip.status, 200);
    assert_eq!(json_str_field(&get_clip.text(), "text").as_deref(), Some(test_clip));
    if let Some(orig) = prev_clip {
        let _ = http_req(
            "POST",
            &format!("/api/clipboard?token={pin}"),
            &[("Content-Type", "text/plain; charset=utf-8")],
            orig.as_bytes(),
        );
    }
    println!("[PASS] 6/7 Two-Way Clipboard Roundtrip");

    // 7. Streaming File Drop (128 KB binary exact match + traversal block)
    let payload: Vec<u8> = (0..131_072usize).map(|i| ((i * 37 + 13) & 0xff) as u8).collect();
    let up = http_req(
        "POST",
        &format!("/api/files/upload?token={pin}&name={TEST_FILE_NAME}"),
        &[("Content-Type", "application/octet-stream")],
        &payload,
    )
    .expect("file upload");
    assert_eq!(up.status, 200);
    let saved_name = json_str_field(&up.text(), "name").expect("saved file name");
    let list = http_req("GET", &format!("/api/files/list?token={pin}"), &[], &[])
        .expect("file list");
    assert_eq!(list.status, 200);
    assert!(list.text().contains(&saved_name));

    let dl = http_req(
        "GET",
        &format!("/api/files/download?name={saved_name}"),
        &[("Cookie", &cookie_hdr)],
        &[],
    )
    .expect("file download via cookie");
    assert_eq!(dl.status, 200);
    assert_eq!(
        dl.headers.get("content-length").map(String::as_str),
        Some("131072")
    );
    assert_eq!(dl.body, payload);
    let cd = dl.headers.get("content-disposition").map(String::as_str).unwrap_or("");
    assert!(cd.contains("filename*=UTF-8''"), "missing RFC 5987 filename*: {cd}");

    // Duplicate filename upload must not overwrite the existing file
    let up_dup = http_req(
        "POST",
        &format!("/api/files/upload?token={pin}&name={TEST_FILE_NAME}"),
        &[("Content-Type", "application/octet-stream")],
        b"second-copy",
    )
    .expect("duplicate file upload");
    assert_eq!(up_dup.status, 200);
    let dup_name = json_str_field(&up_dup.text(), "name").expect("dup file name");
    assert_ne!(dup_name, saved_name, "duplicate upload must get a unique name");
    if let Some(p) = shared_test_file_path_for(&dup_name) {
        let _ = std::fs::remove_file(p);
    }

    // Download filename with spaces & UTF-8 via cookie (no token in query)
    let utf8_name = "rl suite 日本語.txt";
    let utf8_enc = "rl%20suite%20%E6%97%A5%E6%9C%AC%E8%AA%9E.txt";
    let up_utf8 = http_req(
        "POST",
        &format!("/api/files/upload?token={pin}&name={utf8_enc}"),
        &[("Content-Type", "application/octet-stream")],
        b"utf8-ok",
    )
    .expect("utf8 file upload");
    assert_eq!(up_utf8.status, 200);
    let saved_utf8 = json_str_field(&up_utf8.text(), "name").expect("saved utf8 name");
    let dl_utf8 = http_req(
        "GET",
        &format!("/api/files/download?name={utf8_enc}"),
        &[("Cookie", &cookie_hdr)],
        &[],
    )
    .expect("utf8 file download");
    assert_eq!(dl_utf8.status, 200);
    assert_eq!(dl_utf8.body, b"utf8-ok");
    let cd_utf8 = dl_utf8
        .headers
        .get("content-disposition")
        .map(String::as_str)
        .unwrap_or("");
    assert!(
        cd_utf8.contains("filename*=UTF-8''rl%20suite%20%E6%97%A5%E6%9C%AC%E8%AA%9E.txt"),
        "unexpected Content-Disposition: {cd_utf8}"
    );
    if let Some(p) = shared_test_file_path_for(&saved_utf8) {
        let _ = std::fs::remove_file(p);
    }
    if saved_utf8 != utf8_name {
        if let Some(p) = shared_test_file_path_for(utf8_name) {
            let _ = std::fs::remove_file(p);
        }
    }

    assert_eq!(
        http_req(
            "GET",
            &format!("/api/files/download?token={pin}&name=bad;name.txt"),
            &[],
            &[]
        )
        .unwrap()
        .status,
        400
    );

    assert_eq!(
        http_req(
            "GET",
            &format!("/api/files/download?token={pin}&name=../secret.txt"),
            &[],
            &[]
        )
        .unwrap()
        .status,
        400
    );
    assert_eq!(
        http_req(
            "POST",
            &format!("/api/files/upload?token={pin}&name=sub/evil.txt"),
            &[("Content-Type", "application/octet-stream")],
            b"bad",
        )
        .unwrap()
        .status,
        400
    );
    if let Some(p) = shared_test_file_path() {
        let _ = std::fs::remove_file(p);
    }
    println!("[PASS] 7/8 Streaming File Drop (128 KB, cookie auth, dedup, UTF-8 RFC 5987, traversal block)");

    // 8. Regression: Cross-Site Logout Block + Logout -> Re-login (AutoPin & ManualGate)
    assert_eq!(
        http_req("POST", "/api/logout", &[("Sec-Fetch-Site", "cross-site")], &[])
            .unwrap()
            .status,
        403
    );

    // 8a. AutoPin: re-login with stale device_id must NOT lock out the re-logged-in phone
    let relogin_auth = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=ReloginA&device_id={TEST_DEV_A}"),
        &[],
        &[],
    )
    .expect("autopin relogin check");
    assert_eq!(relogin_auth.status, 200);
    let relogin_text = relogin_auth.text();
    let relogin_token = json_str_field(&relogin_text, "token").expect("relogin token");
    let relogin_dev_id = json_str_field(&relogin_text, "device_id").expect("relogin device_id");
    assert_ne!(relogin_dev_id, TEST_DEV_A, "PIN relogin must issue a fresh device_id");
    assert_ne!(relogin_token, dev_token, "PIN relogin must not disclose old device token");

    // Even if client still sends stale device_id={TEST_DEV_A}, server must bind to matched_trusted.id
    let offer_relogin = format!("/api/rtc/offer?token={relogin_token}&device=ReloginA&device_id={TEST_DEV_A}");
    let rtc_relogin = http_req(
        "POST",
        &offer_relogin,
        &[("Content-Type", "application/sdp")],
        sdp.as_bytes(),
    )
    .expect("rtc relogin");
    assert_eq!(rtc_relogin.status, 200);
    assert_eq!(
        http_req("GET", &format!("/api/clipboard?token={relogin_token}"), &[], &[])
            .unwrap()
            .status,
        200,
        "re-logged-in phone must NOT be locked out by its own session"
    );
    assert_eq!(
        http_req("GET", &format!("/api/clipboard?token={dev_token}"), &[], &[])
            .unwrap()
            .status,
        409,
        "old trusted device must not hijack re-logged-in session"
    );
    assert_eq!(
        http_req("POST", "/api/disconnect", &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );

    // 8b. ManualGate: re-login with colliding device_id returns assigned device_id and stays 202 Pending
    assert_eq!(
        http_req("POST", "/api/policy?policy=manual", &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    let mg_req = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=ManualRelogin&device_id={TEST_DEV_A}"),
        &[],
        &[],
    )
    .expect("manual gate relogin");
    assert_eq!(mg_req.status, 202);
    let mg_body = mg_req.text();
    let mg_req_id = json_str_field(&mg_body, "req_id").expect("mg req_id");
    let mg_assigned_id = json_str_field(&mg_body, "device_id").expect("mg assigned device_id");
    assert_ne!(mg_assigned_id, TEST_DEV_A, "ManualGate must not collide with existing trusted ID");

    let mg_poll_pending = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=ManualRelogin&device_id={mg_assigned_id}&req_id={mg_req_id}"),
        &[],
        &[],
    )
    .expect("manual gate pending poll");
    assert_eq!(mg_poll_pending.status, 202, "poll with assigned device_id must stay 202 Pending");

    assert_eq!(
        http_req("POST", &format!("/api/approve?id={mg_req_id}"), &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    let mg_poll_ok = http_req(
        "GET",
        &format!("/api/check?token={pin}&device=ManualRelogin&device_id={mg_assigned_id}&req_id={mg_req_id}"),
        &[],
        &[],
    )
    .expect("manual gate approved poll");
    assert_eq!(mg_poll_ok.status, 200);
    let mg_token = json_str_field(&mg_poll_ok.text(), "token").expect("mg token");
    assert_eq!(
        http_req("GET", &format!("/api/clipboard?token={mg_token}"), &[], &[])
            .unwrap()
            .status,
        200
    );

    assert_eq!(
        http_req("POST", "/api/policy?policy=auto", &csrf_hdr, &[])
            .unwrap()
            .status,
        200
    );
    let _ = http_req(
        "POST",
        &format!("/api/revoke-device?id={relogin_dev_id}"),
        &csrf_hdr,
        &[],
    );
    let _ = http_req(
        "POST",
        &format!("/api/revoke-device?id={mg_assigned_id}"),
        &csrf_hdr,
        &[],
    );
    println!("[PASS] 8/8 Regression: Cross-Site Logout + Logout->Relogin (AutoPin & ManualGate)");
}

#[test]
fn test_ws_input_and_audio_rate_limit() {
    const RL_PORT: u16 = 18092;
    let bin = env!("CARGO_BIN_EXE_remote-laptop");
    let child = Command::new(bin)
        .env("PORT", RL_PORT.to_string())
        .env("NO_OPEN_BROWSER", "1")
        .env("NO_TRAY", "1")
        .env("NO_SINGLE_INSTANCE", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn rate-limit test server");

    struct KillGuard(Child);
    impl Drop for KillGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _guard = KillGuard(child);

    let ws_get = |path: &str| -> Result<u16, String> {
        let addr = format!("127.0.0.1:{RL_PORT}");
        let mut s = TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_secs(2))
            .map_err(|e| e.to_string())?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{RL_PORT}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        s.flush().map_err(|e| e.to_string())?;
        let mut buf = [0u8; 512];
        let n = s.read(&mut buf).map_err(|e| e.to_string())?;
        let head = String::from_utf8_lossy(&buf[..n]);
        let code = head
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        Ok(code)
    };

    let start = Instant::now();
    loop {
        if let Ok(401) = ws_get("/ws-input?token=000000") {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "rate-limit test server did not become ready on port {RL_PORT}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }

    // First failed attempt already recorded above (1/8); alternate /ws-input and /ws-audio
    for i in 1..8 {
        let path = if i % 2 == 0 {
            "/ws-input?token=000000"
        } else {
            "/ws-audio?token=000000"
        };
        assert_eq!(ws_get(path).unwrap(), 401, "attempt {}/8 should be 401", i + 1);
    }

    // After 8 failures, both endpoints must reject with 429 Too Many Requests
    assert_eq!(ws_get("/ws-input?token=000000").unwrap(), 429);
    assert_eq!(ws_get("/ws-audio?token=000000").unwrap(), 429);
}
