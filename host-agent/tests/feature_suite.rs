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

fn shared_test_file_path() -> Option<PathBuf> {
    let profile = std::env::var("USERPROFILE").ok()?;
    Some(
        PathBuf::from(profile)
            .join("Downloads")
            .join("RemoteLaptop")
            .join(TEST_FILE_NAME),
    )
}

struct ServerGuard {
    child: Child,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = http_req("POST", "/api/disconnect", &[], &[]);
        let _ = http_req("POST", "/api/policy?policy=auto", &[], &[]);
        let _ = http_req(
            "POST",
            "/api/permissions?screen=1&mouse=1&keyboard=1&eco=0&awake=1",
            &[],
            &[],
        );
        let _ = http_req(
            "POST",
            &format!("/api/revoke-device?id={TEST_DEV_A}"),
            &[],
            &[],
        );
        let _ = http_req(
            "POST",
            &format!("/api/revoke-device?id={TEST_DEV_B}"),
            &[],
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
    let _guard = ServerGuard { child };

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
    assert_eq!(version, env!("CARGO_PKG_VERSION"));

    // 1. Static UI & Host Console
    let root = http_req("GET", "/", &[], &[]).expect("GET /");
    assert_eq!(root.status, 200);
    assert!(root.text().contains("<div id=\"app\"></div>"));
    let host_html = http_req("GET", "/host", &[], &[]).expect("GET /host");
    assert_eq!(host_html.status, 200);
    println!("[PASS] 1/7 Static UI & Host Console (v{version})");

    // 2. Auth / PIN / Cookie / Invalid PIN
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
    assert!(ok_auth.headers.contains_key("set-cookie"));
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
    println!("[PASS] 2/7 Auth, PIN, Trusted Token & Cookie");

    // 3. Permissions & Manual Gate Approve/Deny
    assert_eq!(
        http_req("POST", "/api/policy?policy=manual", &[], &[])
            .unwrap()
            .status,
        200
    );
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
        http_req("POST", &format!("/api/deny?id={req_id}"), &[], &[])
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
        http_req("POST", "/api/policy?policy=auto", &[], &[])
            .unwrap()
            .status,
        200
    );
    assert_eq!(
        http_req(
            "POST",
            "/api/permissions?screen=1&mouse=1&keyboard=0",
            &[],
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
        http_req("POST", "/api/permissions?keyboard=1", &[], &[])
            .unwrap()
            .status,
        200
    );
    println!("[PASS] 3/7 Permissions & Manual Gate Approve/Deny");

    // 4. WebRTC H.264 + Opus + DataChannel, UDP Takeover & Single-Session Lock
    let sdp = build_sdp_offer();
    let offer_a = format!("/api/rtc/offer?token={pin}&device=SuiteA&device_id={TEST_DEV_A}");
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

    // Immediate same-device takeover must synchronously rebind UDP 18090
    let rtc2 = http_req("POST", &offer_a, &[("Content-Type", "application/sdp")], sdp.as_bytes())
        .expect("rtc takeover 2");
    assert_eq!(rtc2.status, 200);
    assert!(
        rtc2.text().contains(&format!(" {TEST_UDP_PORT} ")),
        "expected UDP port {TEST_UDP_PORT} preserved after takeover"
    );

    // Single-Session Lock rejects a different device while active
    let offer_b = format!("/api/rtc/offer?token={pin}&device=SuiteB&device_id={TEST_DEV_B}");
    let rtc_lock = http_req("POST", &offer_b, &[("Content-Type", "application/sdp")], sdp.as_bytes())
        .expect("rtc lock check");
    assert_eq!(rtc_lock.status, 409);

    // PIN rotation is locked while a phone is connected
    assert_eq!(
        http_req("POST", "/api/rotate-token", &[], &[])
            .unwrap()
            .status,
        409
    );
    assert_eq!(
        http_req("POST", "/api/disconnect", &[], &[])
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
        &format!("/api/files/download?token={pin}&name={saved_name}"),
        &[],
        &[],
    )
    .expect("file download");
    assert_eq!(dl.status, 200);
    assert_eq!(
        dl.headers.get("content-length").map(String::as_str),
        Some("131072")
    );
    assert_eq!(dl.body, payload);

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
    println!("[PASS] 7/7 Streaming File Drop (128 KB exact match + traversal block)");
}
