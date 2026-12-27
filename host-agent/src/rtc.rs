use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::format::Codec;
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{Extension, VideoColorSpace};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF};

use crate::audio::restore_laptop_mute_if_needed;
use crate::config::SystemMonitor;
use crate::input;
use crate::protocol::{
    decode_client_message, encode_cursor_sync, encode_rtt_pong, encode_telemetry, ClientMessage,
};
use crate::AppState;

const OP_DESKTOP_DIMS: u8 = 0x17;

const BT709_COLOR_SPACE: VideoColorSpace = VideoColorSpace {
    primaries: 1,
    transfer: 1,
    matrix: 1,
    range: 1,
    chroma_siting_horizontal: 1,
    chroma_siting_vertical: 0,
    hdr_metadata: None,
};

pub struct DelayGradientController {
    rtt_min_ms: f64,
    rtt_min_at: Instant,
    prev_rtt_ms: f64,
    initialized: bool,
    scale_pct: u8,
    is_wan: bool,
    last_adjust_at: Instant,
    last_congestion_at: Instant,
}

impl DelayGradientController {
    pub fn new(now: Instant, is_wan: bool) -> Self {
        Self {
            rtt_min_ms: 0.0,
            rtt_min_at: now,
            prev_rtt_ms: 0.0,
            initialized: false,
            scale_pct: 100,
            is_wan,
            last_adjust_at: now - Duration::from_secs(10),
            last_congestion_at: now - Duration::from_secs(10),
        }
    }

    pub fn on_rtt_sample(&mut self, rtt_ms: u16, now: Instant) -> u8 {
        if rtt_ms == 0 {
            return self.scale_pct;
        }
        let rtt = rtt_ms as f64;
        if !self.initialized {
            self.initialized = true;
            self.rtt_min_ms = rtt;
            self.rtt_min_at = now;
            self.prev_rtt_ms = rtt;
            return self.scale_pct;
        }

        if rtt < self.rtt_min_ms {
            self.rtt_min_ms = rtt;
            self.rtt_min_at = now;
        } else if now.duration_since(self.rtt_min_at) >= Duration::from_secs(15) {
            self.rtt_min_ms = self.rtt_min_ms * 0.9 + rtt * 0.1;
            self.rtt_min_at = now;
        }

        let queue_delay = rtt - self.rtt_min_ms;
        let gradient = rtt - self.prev_rtt_ms;

        let (congested, recover_ok, step_down, min_scale) = if self.is_wan {
            (queue_delay > 28.0 || gradient >= 22.0, queue_delay <= 8.0, 12u8, 45u8)
        } else {
            // LAN Wi-Fi 2.4 GHz experiences normal 30-110ms airtime jitter with 0% loss
            (queue_delay > 120.0 && gradient >= 45.0, queue_delay <= 55.0, 8u8, 70u8)
        };

        if congested && now.duration_since(self.last_adjust_at) >= Duration::from_millis(500) {
            self.scale_pct = self.scale_pct.saturating_sub(step_down).max(min_scale);
            self.last_congestion_at = now;
            self.last_adjust_at = now;
        } else if recover_ok
            && now.duration_since(self.last_congestion_at) >= Duration::from_secs(2)
            && now.duration_since(self.last_adjust_at) >= Duration::from_secs(1)
        {
            self.scale_pct = (self.scale_pct + 5).min(100);
            self.last_adjust_at = now;
        }

        self.prev_rtt_ms = rtt;
        self.scale_pct
    }

    pub fn on_keyframe_request(&mut self, now: Instant) -> u8 {
        if now.duration_since(self.last_adjust_at) >= Duration::from_secs(1) {
            let (step_down, min_scale) = if self.is_wan { (10u8, 50u8) } else { (5u8, 75u8) };
            self.scale_pct = self.scale_pct.saturating_sub(step_down).max(min_scale);
            self.last_congestion_at = now;
            self.last_adjust_at = now;
        }
        self.scale_pct
    }
}

fn encode_desktop_dims(w: u16, h: u16) -> [u8; 5] {
    let wb = w.to_le_bytes();
    let hb = h.to_le_bytes();
    [OP_DESKTOP_DIMS, wb[0], wb[1], hb[0], hb[1]]
}

pub(crate) fn is_transient_udp_recv_error(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    if matches!(
        err.kind(),
        ErrorKind::ConnectionReset
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionAborted
            | ErrorKind::WouldBlock
            | ErrorKind::Interrupted
            | ErrorKind::TimedOut
    ) {
        return true;
    }
    // Windows Winsock2 transient UDP errors:
    // 10054 WSAECONNRESET, 10052 WSAENETRESET, 10035 WSAEWOULDBLOCK,
    // 10040 WSAEMSGSIZE, 10061 WSAECONNREFUSED, 10065 WSAEHOSTUNREACH, 10051 WSAENETUNREACH
    matches!(
        err.raw_os_error(),
        Some(10054 | 10052 | 10035 | 10040 | 10061 | 10065 | 10051)
    )
}

fn bind_rtc_udp_sockets(preferred_port: u16, ips: &[IpAddr]) -> Result<Vec<Arc<UdpSocket>>, String> {
    let mut seen = HashSet::new();
    let mut unique_ips = Vec::new();
    for &ip in ips {
        if seen.insert(ip) {
            unique_ips.push(ip);
        }
    }
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    if seen.insert(lo) {
        unique_ips.push(lo);
    }

    let mut sockets = Vec::new();
    for ip in unique_ips {
        let addr = SocketAddr::new(ip, preferred_port);
        let mut bound_pref = None;
        for attempt in 0..5 {
            match std::net::UdpSocket::bind(addr) {
                Ok(s) => {
                    bound_pref = Some(s);
                    break;
                }
                Err(_) if attempt < 4 => std::thread::sleep(Duration::from_millis(25)),
                Err(_) => break,
            }
        }
        let sock = match bound_pref.ok_or(()).or_else(|_| std::net::UdpSocket::bind(SocketAddr::new(ip, 0))) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[RTC] UDP bind skip {ip}: {e}");
                continue;
            }
        };
        if let Err(e) = sock.set_nonblocking(true) {
            eprintln!("[RTC] set_nonblocking failed on {ip}: {e}");
            continue;
        }
        unsafe {
            let raw = SOCKET(sock.as_raw_socket() as usize);
            let buf_bytes: [u8; 4] = (1_048_576i32).to_ne_bytes();
            let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(&buf_bytes));
            let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(&buf_bytes));
        }
        match UdpSocket::from_std(sock) {
            Ok(async_sock) => sockets.push(Arc::new(async_sock)),
            Err(e) => eprintln!("[RTC] tokio UdpSocket wrap failed on {ip}: {e}"),
        }
    }

    if sockets.is_empty() {
        return Err("Failed to bind any UDP socket for WebRTC".to_owned());
    }
    Ok(sockets)
}

pub(crate) fn should_accept_pli(last_pli_at: Option<Instant>, now: Instant) -> bool {
    last_pli_at
        .map(|t| now.duration_since(t) >= Duration::from_millis(150))
        .unwrap_or(true)
}

fn pick_h264_pt(rtc: &mut Rtc, mid: Mid) -> Option<Pt> {
    let writer = rtc.writer(mid)?;
    let mut fallback: Option<Pt> = None;
    let mut best: Option<(u8, Pt)> = None;
    for p in writer.payload_params() {
        if p.spec().codec != Codec::H264 {
            continue;
        }
        let pt = p.pt();
        if fallback.is_none() {
            fallback = Some(pt);
        }
        let profile = p
            .spec()
            .format
            .profile_level_id
            .map(|id| (id >> 16) as u8)
            .unwrap_or(0x42);
        let score = match profile {
            0x4d => 4, // Main (CABAC)
            0x64 => 3, // High
            0x42 => 2, // Baseline
            _ => 1,
        };
        if best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, pt));
        }
    }
    best.map(|(_, pt)| pt).or(fallback)
}

fn pick_opus_pt(rtc: &mut Rtc, mid: Mid) -> Option<Pt> {
    let writer = rtc.writer(mid)?;
    for p in writer.payload_params() {
        if p.spec().codec == Codec::Opus {
            return Some(p.pt());
        }
    }
    None
}

fn send_udp_packet(sock: &UdpSocket, data: &[u8], dst: SocketAddr) {
    if let Err(err) = sock.try_send_to(data, dst) {
        if err.kind() == std::io::ErrorKind::WouldBlock {
            std::thread::yield_now();
            let _ = sock.try_send_to(data, dst);
        }
    }
}

fn drain_rtc_outputs(
    rtc: &mut Rtc,
    sockets: &[(SocketAddr, Arc<UdpSocket>)],
    video_mid: &mut Option<Mid>,
    video_pt: &mut Option<Pt>,
    audio_mid: &mut Option<Mid>,
    audio_pt: &mut Option<Pt>,
    ctrl_id: &mut Option<ChannelId>,
    input_id: &mut Option<ChannelId>,
    connected: &mut bool,
    closed: &mut bool,
    ice_disconnected_since: &mut Option<Instant>,
    pending_cmds: &mut Vec<ClientMessage>,
    cursor_to_send: &mut Option<[u8; 5]>,
    dg_ctrl: &mut DelayGradientController,
    last_pli_at: &mut Option<Instant>,
    state: &AppState,
) -> Instant {
    const MAX_IMMEDIATE_STEPS: u32 = 48;
    let mut immediate_steps = 0u32;
    loop {
        match rtc.poll_output() {
            Ok(Output::Timeout(t)) => {
                let now = Instant::now();
                if immediate_steps < MAX_IMMEDIATE_STEPS && t <= now + Duration::from_micros(250) {
                    immediate_steps += 1;
                    let tick = now.max(t);
                    if let Err(e) = rtc.handle_input(Input::Timeout(tick)) {
                        eprintln!("[RTC] immediate timeout error: {e}");
                        *closed = true;
                        return tick + Duration::from_secs(1);
                    }
                    continue;
                }
                return t;
            }
            Ok(Output::Transmit(tx)) => {
                if let Some((_, sock)) = sockets.iter().find(|(a, _)| *a == tx.source) {
                    send_udp_packet(sock, &tx.contents, tx.destination);
                } else if let Some((_, sock)) = sockets.first() {
                    send_udp_packet(sock, &tx.contents, tx.destination);
                }
                state
                    .bytes_sent
                    .fetch_add(tx.contents.len() as u64, Ordering::Relaxed);
            }
            Ok(Output::Event(ev)) => match ev {
                Event::Connected => {
                    *connected = true;
                    *ice_disconnected_since = None;
                    state.controls.force_keyframe.store(true, Ordering::Relaxed);
                    state.controls.wake_capture.store(true, Ordering::Relaxed);
                }
                Event::MediaAdded(m) => {
                    if m.kind == MediaKind::Video {
                        *video_mid = Some(m.mid);
                        *video_pt = pick_h264_pt(rtc, m.mid);
                        println!("[RTC] Video media negotiated: mid={:?} pt={:?}", m.mid, *video_pt);
                    } else if m.kind == MediaKind::Audio {
                        *audio_mid = Some(m.mid);
                        *audio_pt = pick_opus_pt(rtc, m.mid);
                        println!("[RTC] Audio Opus negotiated: mid={:?} pt={:?}", m.mid, *audio_pt);
                    }
                }
                Event::KeyframeRequest(_) => {
                    let now = Instant::now();
                    if should_accept_pli(*last_pli_at, now) {
                        *last_pli_at = Some(now);
                        let next_scale = dg_ctrl.on_keyframe_request(now);
                        state
                            .controls
                            .bwe_scale_pct
                            .store(next_scale, Ordering::Relaxed);
                        state.controls.force_keyframe.store(true, Ordering::Relaxed);
                        state.controls.wake_capture.store(true, Ordering::Relaxed);
                    }
                }
                Event::EgressBitrateEstimate(bwe) => {
                    let est_bps = match bwe {
                        BweKind::Twcc { estimate, .. } => estimate.as_u64(),
                        BweKind::Remb { estimate, .. } => estimate.as_u64(),
                        _ => 0,
                    };
                    if est_bps > 0 {
                        state
                            .controls
                            .bwe_bitrate_bps
                            .store(est_bps.min(u32::MAX as u64) as u32, Ordering::Relaxed);
                    }
                }
                Event::ChannelOpen(id, label) => {
                    if label == "ctrl" {
                        *ctrl_id = Some(id);
                        let (cx, cy) = input::get_cursor_pos();
                        *cursor_to_send = Some(encode_cursor_sync(cx, cy));
                    } else if label == "input" {
                        *input_id = Some(id);
                    }
                }
                Event::ChannelClose(id) => {
                    if *ctrl_id == Some(id) {
                        *ctrl_id = None;
                    }
                    if *input_id == Some(id) {
                        *input_id = None;
                    }
                }
                Event::ChannelData(cd) => {
                    if let Some(cmd) = decode_client_message(&cd.data) {
                        pending_cmds.push(cmd);
                    }
                }
                Event::IceConnectionStateChange(IceConnectionState::Connected)
                | Event::IceConnectionStateChange(IceConnectionState::Completed) => {
                    *ice_disconnected_since = None;
                }
                Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                    if ice_disconnected_since.is_none() {
                        *ice_disconnected_since = Some(Instant::now());
                    }
                }
                Event::Closed => {
                    *closed = true;
                }
                _ => {}
            },
            Err(e) => {
                eprintln!("[RTC] poll_output error: {e}");
                *closed = true;
                return Instant::now() + Duration::from_secs(1);
            }
        }
    }
}

pub async fn start_rtc_session(
    offer_sdp: String,
    state: AppState,
    session_id: u64,
    mut cancel_rx: oneshot::Receiver<()>,
    done_tx: oneshot::Sender<()>,
    is_wan: bool,
) -> Result<(String, u16, u16), String> {
    let fresh_net = crate::config::detect_network_ips();
    let mut ips: Vec<IpAddr> = Vec::new();
    ips.extend(fresh_net.usb_ips.iter().copied().map(IpAddr::V4));
    ips.extend(fresh_net.lan_ips.iter().copied().map(IpAddr::V4));
    ips.extend(fresh_net.tailscale_ips.iter().copied().map(IpAddr::V4));
    ips.extend(fresh_net.ipv6_ips.iter().take(2).copied().map(IpAddr::V6));
    if let Ok(mut net) = state.network.write() {
        *net = fresh_net;
    }
    let udp_port = state.config.port.saturating_add(1);
    let raw_sockets = bind_rtc_udp_sockets(udp_port, &ips)?;
    let mut sockets: Vec<(SocketAddr, Arc<UdpSocket>)> = Vec::with_capacity(raw_sockets.len());
    for s in raw_sockets {
        if let Ok(addr) = s.local_addr() {
            sockets.push((addr, s));
        }
    }
    if sockets.is_empty() {
        return Err("No bound UDP addresses for WebRTC".to_owned());
    }

    let mut builder = Rtc::builder()
        .clear_codecs()
        .enable_h264(true)
        .enable_opus(true, false)
        .set_extension(6, Extension::PlayoutDelay)
        .set_extension(8, Extension::ColorSpace)
        .set_ice_lite(true);
    if is_wan {
        builder = builder.enable_bwe(Some(Bitrate::mbps(4)));
    }
    let mut rtc = builder.build(Instant::now());
    if is_wan {
        rtc.bwe().set_bitrate(Bitrate::ZERO, Bitrate::mbps(6));
    }

    for (addr, _) in &sockets {
        if let Ok(cand) = Candidate::host(*addr, "udp") {
            rtc.add_local_candidate(cand);
        }
    }

    let offer = SdpOffer::from_sdp_string(&offer_sdp)
        .map_err(|e| format!("Invalid SDP offer: {e}"))?;
    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|e| format!("accept_offer failed: {e}"))?;
    let answer_sdp = answer.to_sdp_string();

    let (dw, dh) = input::get_desktop_size();

    let state_task = state.clone();
    tokio::spawn(async move {
        struct DoneSignal(Option<oneshot::Sender<()>>);
        impl Drop for DoneSignal {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }
        // Drop order is LIFO: recv_tasks -> sockets (frees UDP 8081) -> _guard -> _done_signal.
        let _done_signal = DoneSignal(Some(done_tx));

        struct RtcSessionGuard {
            session_id: u64,
            state: AppState,
        }
        impl Drop for RtcSessionGuard {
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
                    self.state.controls.rtc_active.store(false, Ordering::Release);
                    self.state.controls.bwe_bitrate_bps.store(0, Ordering::Relaxed);
                    self.state.controls.bwe_scale_pct.store(100, Ordering::Relaxed);
                    self.state.controls.use_h264.store(false, Ordering::Release);
                    self.state.controls.has_client.store(false, Ordering::SeqCst);
                    self.state.controls.is_wan_client.store(false, Ordering::Relaxed);
                    self.state.controls.max_client_w.store(0, Ordering::Relaxed);
                    self.state.controls.max_client_h.store(0, Ordering::Relaxed);
                    self.state.audio_controls.rtc_audio_active.store(false, Ordering::SeqCst);
                    self.state.audio_controls.ultra_eco.store(false, Ordering::Relaxed);
                    self.state.audio_controls.enabled.store(false, Ordering::SeqCst);
                    restore_laptop_mute_if_needed(&self.state.audio_controls);
                    input::release_stuck_inputs();
                    self.state.session_active.store(false, Ordering::SeqCst);
                    if let Ok(mut g) = self.state.connected_client.write() {
                        *g = None;
                    }
                }
            }
        }

        let _guard = RtcSessionGuard {
            session_id,
            state: state_task.clone(),
        };

        if let Ok(g) = state_task.connected_client.read() {
            if let Some(c) = g.as_ref() {
                println!(
                    "[RTC] session #{session_id} started ({} / {}) [{}] udp_addrs={}",
                    c.ip,
                    c.device,
                    if is_wan { "WAN/Tailscale" } else { "LAN" },
                    sockets.len()
                );
            }
        }

        state_task.controls.is_wan_client.store(is_wan, Ordering::Relaxed);
        state_task.controls.bwe_bitrate_bps.store(0, Ordering::Relaxed);
        state_task.controls.bwe_scale_pct.store(100, Ordering::Relaxed);
        state_task.controls.use_h264.store(true, Ordering::Release);
        state_task.controls.rtc_active.store(true, Ordering::Release);
        state_task.controls.frame_queued.store(false, Ordering::Release);
        state_task.controls.in_flight_frames.store(0, Ordering::Release);
        state_task.controls.force_keyframe.store(true, Ordering::Relaxed);
        state_task.controls.has_client.store(true, Ordering::SeqCst);
        state_task.controls.wake_capture.store(true, Ordering::Relaxed);

        let (udp_tx, mut udp_rx) = mpsc::channel::<(SocketAddr, SocketAddr, Vec<u8>)>(128);
        let mut recv_tasks = Vec::with_capacity(sockets.len());
        for (local_addr, sock) in &sockets {
            let local_addr = *local_addr;
            let sock = sock.clone();
            let tx = udp_tx.clone();
            recv_tasks.push(tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                loop {
                    match sock.recv_from(&mut buf).await {
                        Ok((n, src)) => {
                            if tx.try_send((local_addr, src, buf[..n].to_vec())).is_err() {
                                continue;
                            }
                        }
                        Err(e) if is_transient_udp_recv_error(&e) => continue,
                        Err(e) => {
                            eprintln!("[RTC] fatal UDP recv error on {local_addr}: {e}");
                            break;
                        }
                    }
                }
            }));
        }
        drop(udp_tx);

        let mut video_rx = state_task.rtc_video_tx.subscribe();
        let mut opus_rx = state_task.rtc_audio_tx.subscribe();
        let mut cursor_rx = state_task.cursor_rx.clone();
        let _ = cursor_rx.borrow_and_update();
        let mut cursor_shape_rx = state_task.cursor_shape_rx.clone();
        let _ = cursor_shape_rx.borrow_and_update();
        let mut dg_ctrl = DelayGradientController::new(Instant::now(), is_wan);
        let mut last_pli_at: Option<Instant> = None;
        let mut sys_mon = SystemMonitor::new();
        let mut telemetry_tick = tokio::time::interval(Duration::from_millis(1500));
        let mut sent_init_shape = false;

        let mut video_mid: Option<Mid> = None;
        let mut video_pt: Option<Pt> = None;
        let mut audio_mid: Option<Mid> = None;
        let mut audio_pt: Option<Pt> = None;
        let mut ctrl_id: Option<ChannelId> = None;
        let mut input_id: Option<ChannelId> = None;
        let mut connected = false;
        let mut closed = false;
        let mut ice_disconnected_since: Option<Instant> = None;
        let mut last_desktop_dims: (u16, u16) = (0, 0);
        let mut last_cursor_push = Instant::now() - Duration::from_secs(1);
        let mut last_sent_cursor: Option<[u8; 5]> = None;
        let mut pending_cmds = Vec::new();
        let mut pending_cursor: Option<[u8; 5]> = None;
        let mut cursor_flush = tokio::time::interval(Duration::from_millis(12));

        let mut next_timeout = drain_rtc_outputs(
            &mut rtc,
            &sockets,
            &mut video_mid,
            &mut video_pt,
            &mut audio_mid,
            &mut audio_pt,
            &mut ctrl_id,
            &mut input_id,
            &mut connected,
            &mut closed,
            &mut ice_disconnected_since,
            &mut pending_cmds,
            &mut pending_cursor,
            &mut dg_ctrl,
            &mut last_pli_at,
            &state_task,
        );

        let mut close_reason = "closed".to_owned();

        while !closed {
            if let Some(since) = ice_disconnected_since {
                if since.elapsed() >= Duration::from_secs(20) {
                    close_reason = "ice_disconnected_timeout".to_owned();
                    rtc.disconnect();
                    break;
                }
            }
            // Process any decoded client control/input commands & drain outputs once per batch
            if !pending_cmds.is_empty() {
                let cmds: Vec<ClientMessage> = pending_cmds.drain(..).collect();
                let mut wrote_ctrl = false;
                for cmd in cmds {
                    match cmd {
                        ClientMessage::MouseMove { dx, dy } => {
                            if state_task.permissions.allow_mouse.load(Ordering::Relaxed) {
                                input::move_mouse_rel(dx, dy);
                                let (cx, cy) = input::get_cursor_pos();
                                let pkt = encode_cursor_sync(cx, cy);
                                if last_sent_cursor != Some(pkt) {
                                    if last_cursor_push.elapsed() >= Duration::from_millis(12) {
                                        if let Some(cid) = ctrl_id {
                                            pending_cursor = None;
                                            if let Some(mut ch) = rtc.channel(cid) {
                                                let _ = ch.write(true, &pkt);
                                                last_sent_cursor = Some(pkt);
                                                wrote_ctrl = true;
                                            }
                                            last_cursor_push = Instant::now();
                                        } else {
                                            pending_cursor = Some(pkt);
                                        }
                                    } else {
                                        pending_cursor = Some(pkt);
                                    }
                                }
                            }
                        }
                        ClientMessage::MouseAbs { x, y } => {
                            if state_task.permissions.allow_mouse.load(Ordering::Relaxed) {
                                input::move_mouse_abs(x, y);
                                state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                                let (cx, cy) = input::get_cursor_pos();
                                let pkt = encode_cursor_sync(cx, cy);
                                if last_cursor_push.elapsed() >= Duration::from_millis(12) {
                                    if let Some(cid) = ctrl_id {
                                        pending_cursor = None;
                                        if let Some(mut ch) = rtc.channel(cid) {
                                            let _ = ch.write(true, &pkt);
                                            last_sent_cursor = Some(pkt);
                                            wrote_ctrl = true;
                                        }
                                        last_cursor_push = Instant::now();
                                    } else {
                                        pending_cursor = Some(pkt);
                                    }
                                } else {
                                    pending_cursor = Some(pkt);
                                }
                            }
                        }
                        ClientMessage::MouseButton { button, action } => {
                            if state_task.permissions.allow_mouse.load(Ordering::Relaxed) {
                                input::mouse_button(button, action);
                                state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                            }
                        }
                        ClientMessage::MouseScroll { scroll_x, scroll_y } => {
                            if state_task.permissions.allow_mouse.load(Ordering::Relaxed) {
                                input::mouse_scroll(scroll_x, scroll_y);
                            }
                        }
                        ClientMessage::VkKey { vk_code, action } => {
                            if state_task.permissions.allow_keyboard.load(Ordering::Relaxed) {
                                input::key_vk(vk_code, action);
                                state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                            }
                        }
                        ClientMessage::TextUtf8(text) => {
                            if state_task.permissions.allow_keyboard.load(Ordering::Relaxed) {
                                input::inject_unicode_text(&text);
                                state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                            }
                        }
                        ClientMessage::StreamConfig { quality, max_fps } => {
                            state_task.audio_controls.ultra_eco.store(quality <= 30, Ordering::Relaxed);
                            let prev_fps = state_task.controls.max_fps.swap(max_fps, Ordering::Relaxed);
                            let prev_q = state_task.controls.quality.swap(quality, Ordering::Relaxed);
                            if (prev_fps == 0 && max_fps > 0) || prev_q != quality {
                                state_task.controls.force_keyframe.store(true, Ordering::Relaxed);
                            }
                            if prev_fps != max_fps || prev_q != quality {
                                state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                            }
                        }
                        ClientMessage::RttPing { ts_ms, last_rtt } => {
                            state_task.controls.rtt_ms.store(last_rtt, Ordering::Relaxed);
                            let next_scale = dg_ctrl.on_rtt_sample(last_rtt, Instant::now());
                            state_task
                                .controls
                                .bwe_scale_pct
                                .store(next_scale, Ordering::Relaxed);
                            if let Some(cid) = ctrl_id {
                                let pong = encode_rtt_pong(ts_ms);
                                if let Some(mut ch) = rtc.channel(cid) {
                                    let _ = ch.write(true, &pong);
                                    wrote_ctrl = true;
                                }
                            }
                        }
                        ClientMessage::RequestKeyframe => {
                            state_task.controls.force_keyframe.store(true, Ordering::Relaxed);
                            state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                        }
                        ClientMessage::AudioConfig(enable) => {
                            state_task.audio_controls.enabled.store(enable, Ordering::SeqCst);
                            state_task
                                .audio_controls
                                .rtc_audio_active
                                .store(enable, Ordering::SeqCst);
                            if !enable {
                                restore_laptop_mute_if_needed(&state_task.audio_controls);
                            }
                        }
                        ClientMessage::ViewportHint { max_w, max_h } => {
                            let pw = state_task.controls.max_client_w.swap(max_w, Ordering::Relaxed);
                            let ph = state_task.controls.max_client_h.swap(max_h, Ordering::Relaxed);
                            if pw != max_w || ph != max_h {
                                state_task.controls.force_keyframe.store(true, Ordering::Relaxed);
                                state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                            }
                        }
                        ClientMessage::FrameAck | ClientMessage::SetCodec(_) => {}
                    }
                }
                if wrote_ctrl {
                    next_timeout = drain_rtc_outputs(
                        &mut rtc,
                        &sockets,
                        &mut video_mid,
                        &mut video_pt,
                        &mut audio_mid,
                        &mut audio_pt,
                        &mut ctrl_id,
                        &mut input_id,
                        &mut connected,
                        &mut closed,
                        &mut ice_disconnected_since,
                        &mut pending_cmds,
                        &mut pending_cursor,
                        &mut dg_ctrl,
                        &mut last_pli_at,
                        &state_task,
                    );
                }
            }

            if let Some(cid) = ctrl_id {
                if !sent_init_shape {
                    sent_init_shape = true;
                    let shape = cursor_shape_rx.borrow().clone();
                    if !shape.is_empty() {
                        if let Some(mut ch) = rtc.channel(cid) {
                            let _ = ch.write(true, shape.as_slice());
                        }
                        next_timeout = drain_rtc_outputs(
                            &mut rtc,
                            &sockets,
                            &mut video_mid,
                            &mut video_pt,
                            &mut audio_mid,
                            &mut audio_pt,
                            &mut ctrl_id,
                            &mut input_id,
                            &mut connected,
                            &mut closed,
                            &mut ice_disconnected_since,
                            &mut pending_cmds,
                            &mut pending_cursor,
                            &mut dg_ctrl,
                            &mut last_pli_at,
                            &state_task,
                        );
                    }
                }
            } else {
                sent_init_shape = false;
            }

            if let Some(pkt) = pending_cursor {
                if let Some(cid) = ctrl_id {
                    if last_cursor_push.elapsed() >= Duration::from_millis(8) {
                        pending_cursor = None;
                        if let Some(mut ch) = rtc.channel(cid) {
                            let _ = ch.write(true, &pkt);
                            last_sent_cursor = Some(pkt);
                        }
                        last_cursor_push = Instant::now();
                        next_timeout = drain_rtc_outputs(
                            &mut rtc,
                            &sockets,
                            &mut video_mid,
                            &mut video_pt,
                            &mut audio_mid,
                            &mut audio_pt,
                            &mut ctrl_id,
                            &mut input_id,
                            &mut connected,
                            &mut closed,
                            &mut ice_disconnected_since,
                            &mut pending_cmds,
                            &mut pending_cursor,
                            &mut dg_ctrl,
                            &mut last_pli_at,
                            &state_task,
                        );
                    }
                }
            }

            let now = Instant::now();
            if next_timeout <= now {
                let _ = rtc.handle_input(Input::Timeout(now));
                next_timeout = drain_rtc_outputs(
                    &mut rtc,
                    &sockets,
                    &mut video_mid,
                    &mut video_pt,
                    &mut audio_mid,
                    &mut audio_pt,
                    &mut ctrl_id,
                    &mut input_id,
                    &mut connected,
                    &mut closed,
                    &mut ice_disconnected_since,
                    &mut pending_cmds,
                    &mut pending_cursor,
                    &mut dg_ctrl,
                    &mut last_pli_at,
                    &state_task,
                );
                if closed {
                    break;
                }
            }
            let sleep_dur = next_timeout
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(200));
            let timeout_deadline = tokio::time::Instant::now() + sleep_dur;

            tokio::select! {
                biased;
                _ = &mut cancel_rx => {
                    close_reason = "taken_over_or_revoked".to_owned();
                    rtc.disconnect();
                    break;
                }
                Some((local_addr, src, data)) = udp_rx.recv() => {
                    let mut next_pkt = Some((local_addr, src, data));
                    let mut drained = 0u32;
                    let mut handled_any = false;
                    while let Some((la, s, d)) = next_pkt.take() {
                        if let Ok(contents) = d.as_slice().try_into() {
                            let input = Input::Receive(
                                Instant::now(),
                                Receive {
                                    proto: Protocol::Udp,
                                    source: s,
                                    destination: la,
                                    contents,
                                },
                            );
                            if let Err(e) = rtc.handle_input(input) {
                                eprintln!("[RTC] handle_input error: {e}");
                            }
                            handled_any = true;
                        }
                        drained += 1;
                        if closed || drained >= 8 {
                            break;
                        }
                        next_pkt = udp_rx.try_recv().ok();
                    }
                    if handled_any && !closed {
                        next_timeout = drain_rtc_outputs(
                            &mut rtc,
                            &sockets,
                            &mut video_mid,
                            &mut video_pt,
                            &mut audio_mid,
                            &mut audio_pt,
                            &mut ctrl_id,
                            &mut input_id,
                            &mut connected,
                            &mut closed,
                            &mut ice_disconnected_since,
                            &mut pending_cmds,
                            &mut pending_cursor,
                            &mut dg_ctrl,
                            &mut last_pli_at,
                            &state_task,
                        );
                    }
                }
                res = opus_rx.recv(), if connected && audio_mid.is_some() && audio_pt.is_some() && state_task.audio_controls.rtc_audio_active.load(Ordering::Relaxed) => {
                    match res {
                        Ok(pkt) => {
                            if let (Some(amid), Some(apt)) = (audio_mid, audio_pt) {
                                if let Some(writer) = rtc.writer(amid) {
                                    let rtp_time = MediaTime::new(pkt.ts_48k, Frequency::FORTY_EIGHT_KHZ);
                                    let _ = writer
                                        .start_of_talkspurt(pkt.talkspurt)
                                        .write(apt, Instant::now(), rtp_time, pkt.data.as_slice());
                                }
                                next_timeout = drain_rtc_outputs(
                                    &mut rtc,
                                    &sockets,
                                    &mut video_mid,
                                    &mut video_pt,
                                    &mut audio_mid,
                                    &mut audio_pt,
                                    &mut ctrl_id,
                                    &mut input_id,
                                    &mut connected,
                                    &mut closed,
                                    &mut ice_disconnected_since,
                                    &mut pending_cmds,
                                    &mut pending_cursor,
                                    &mut dg_ctrl,
                                    &mut last_pli_at,
                                    &state_task,
                                );
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                    }
                }
                _ = tokio::time::sleep_until(timeout_deadline) => {
                    let _ = rtc.handle_input(Input::Timeout(Instant::now().max(next_timeout)));
                    next_timeout = drain_rtc_outputs(
                        &mut rtc,
                        &sockets,
                        &mut video_mid,
                        &mut video_pt,
                        &mut audio_mid,
                        &mut audio_pt,
                        &mut ctrl_id,
                        &mut input_id,
                        &mut connected,
                        &mut closed,
                        &mut ice_disconnected_since,
                        &mut pending_cmds,
                        &mut pending_cursor,
                        &mut dg_ctrl,
                        &mut last_pli_at,
                        &state_task,
                    );
                }
                res = video_rx.recv() => {
                    match res {
                        Ok(sample) => {
                            // Never drop P-frames! Only discard queued frames when a newer IDR arrives.
                            let mut batch = Vec::with_capacity(4);
                            batch.push(sample);
                            while let Ok(newer) = video_rx.try_recv() {
                                if newer.is_idr {
                                    batch.clear();
                                }
                                batch.push(newer);
                            }
                            if connected {
                                if let (Some(mid), Some(pt)) = (video_mid, video_pt) {
                                    let (min_pd_ms, max_pd_ms): (u64, u64) =
                                        if is_wan { (10, 60) } else { (0, 20) };
                                    for sample in batch {
                                        if sample.desktop_w > 0
                                            && sample.desktop_h > 0
                                            && (sample.desktop_w, sample.desktop_h) != last_desktop_dims
                                        {
                                            last_desktop_dims = (sample.desktop_w, sample.desktop_h);
                                            if let Some(cid) = ctrl_id {
                                                let pkt = encode_desktop_dims(
                                                    sample.desktop_w,
                                                    sample.desktop_h,
                                                );
                                                if let Some(mut ch) = rtc.channel(cid) {
                                                    let _ = ch.write(true, &pkt);
                                                }
                                                let _ = drain_rtc_outputs(
                                                    &mut rtc,
                                                    &sockets,
                                                    &mut video_mid,
                                                    &mut video_pt,
                                                    &mut audio_mid,
                                                    &mut audio_pt,
                                                    &mut ctrl_id,
                                                    &mut input_id,
                                                    &mut connected,
                                                    &mut closed,
                                                    &mut ice_disconnected_since,
                                                    &mut pending_cmds,
                                                    &mut pending_cursor,
                                                    &mut dg_ctrl,
                                                    &mut last_pli_at,
                                                    &state_task,
                                                );
                                            }
                                        }

                                        if let Some(writer) = rtc.writer(mid) {
                                            let rtp_time =
                                                MediaTime::new(sample.ts_90k, Frequency::NINETY_KHZ);
                                            let mut w = writer.playout_delay(
                                                MediaTime::new(
                                                    min_pd_ms * 90,
                                                    Frequency::NINETY_KHZ,
                                                ),
                                                MediaTime::new(
                                                    max_pd_ms * 90,
                                                    Frequency::NINETY_KHZ,
                                                ),
                                            );
                                            if sample.is_idr {
                                                w = w.color_space(BT709_COLOR_SPACE);
                                            }
                                            let _ = w.write(
                                                pt,
                                                Instant::now(),
                                                rtp_time,
                                                sample.data.as_slice(),
                                            );
                                        }
                                        next_timeout = drain_rtc_outputs(
                                            &mut rtc,
                                            &sockets,
                                            &mut video_mid,
                                            &mut video_pt,
                                            &mut audio_mid,
                                            &mut audio_pt,
                                            &mut ctrl_id,
                                            &mut input_id,
                                            &mut connected,
                                            &mut closed,
                                            &mut ice_disconnected_since,
                                            &mut pending_cmds,
                                            &mut pending_cursor,
                                            &mut dg_ctrl,
                                            &mut last_pli_at,
                                            &state_task,
                                        );
                                    }
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            state_task.controls.force_keyframe.store(true, Ordering::Relaxed);
                            state_task.controls.wake_capture.store(true, Ordering::Relaxed);
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            close_reason = "video_channel_closed".to_owned();
                            break;
                        }
                    }
                }
                res = cursor_shape_rx.changed(), if connected && ctrl_id.is_some() => {
                    if res.is_ok() {
                        let shape = cursor_shape_rx.borrow_and_update().clone();
                        if !shape.is_empty() {
                            if let Some(cid) = ctrl_id {
                                if let Some(mut ch) = rtc.channel(cid) {
                                    let _ = ch.write(true, shape.as_slice());
                                }
                                next_timeout = drain_rtc_outputs(
                                    &mut rtc,
                                    &sockets,
                                    &mut video_mid,
                                    &mut video_pt,
                                    &mut audio_mid,
                                    &mut audio_pt,
                                    &mut ctrl_id,
                                    &mut input_id,
                                    &mut connected,
                                    &mut closed,
                                    &mut ice_disconnected_since,
                                    &mut pending_cmds,
                                    &mut pending_cursor,
                                    &mut dg_ctrl,
                                    &mut last_pli_at,
                                    &state_task,
                                );
                            }
                        }
                    }
                }
                _ = telemetry_tick.tick(), if connected && ctrl_id.is_some() => {
                    let sys = sys_mon.sample();
                    let blt_us = state_task.controls.last_blt_us.load(Ordering::Relaxed).min(65535) as u16;
                    let enc_us = state_task.controls.last_encode_us.load(Ordering::Relaxed).min(65535) as u16;
                    let br_kbps = state_task.controls.last_bitrate_kbps.load(Ordering::Relaxed);
                    let bwe_scale = state_task.controls.bwe_scale_pct.load(Ordering::Relaxed);
                    let pkt = encode_telemetry(
                        blt_us,
                        enc_us,
                        br_kbps,
                        bwe_scale,
                        sys.cpu_pct,
                        sys.ram_pct,
                        sys.batt_pct,
                        sys.charging,
                    );
                    if let Some(cid) = ctrl_id {
                        if let Some(mut ch) = rtc.channel(cid) {
                            let _ = ch.write(true, &pkt);
                        }
                        next_timeout = drain_rtc_outputs(
                            &mut rtc,
                            &sockets,
                            &mut video_mid,
                            &mut video_pt,
                            &mut audio_mid,
                            &mut audio_pt,
                            &mut ctrl_id,
                            &mut input_id,
                            &mut connected,
                            &mut closed,
                            &mut ice_disconnected_since,
                            &mut pending_cmds,
                            &mut pending_cursor,
                            &mut dg_ctrl,
                            &mut last_pli_at,
                            &state_task,
                        );
                    }
                }
                res = cursor_rx.changed() => {
                    if res.is_ok() {
                        let pkt = *cursor_rx.borrow_and_update();
                        if last_sent_cursor != Some(pkt) {
                            pending_cursor = Some(pkt);
                        }
                    }
                }
                _ = cursor_flush.tick(), if pending_cursor.is_some() => {}
            }
        }

        for t in recv_tasks {
            t.abort();
        }
        drop(sockets);
        println!("[RTC] session #{session_id} closed: {close_reason}");
    });

    Ok((answer_sdp, dw, dh))
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::media::Direction;

    #[test]
    fn test_str0m_h264_sdp_offer_answer_and_dc() {
        let now = Instant::now();
        let addr_a: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let addr_b: SocketAddr = "127.0.0.1:41002".parse().unwrap();

        let mut client = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .set_extension(6, Extension::PlayoutDelay)
            .set_extension(7, Extension::VideoContentType)
            .build(now);
        let mut server = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .set_extension(6, Extension::PlayoutDelay)
            .set_extension(7, Extension::VideoContentType)
            .enable_bwe(Some(Bitrate::mbps(3)))
            .set_ice_lite(true)
            .build(now);

        client.add_local_candidate(Candidate::host(addr_a, "udp").unwrap());
        server.add_local_candidate(Candidate::host(addr_b, "udp").unwrap());

        let mut ch = client.sdp_api();
        let _vid_mid = ch.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let dc_id = ch.add_channel("ctrl".to_owned());
        let (offer, pending) = ch.apply().expect("offer");
        let answer = server.sdp_api().accept_offer(offer).expect("accept_offer");
        let answer_sdp = answer.to_sdp_string();
        assert!(
            answer_sdp.contains("playout-delay"),
            "SDP answer must negotiate playout-delay extension"
        );
        client.sdp_api().accept_answer(pending, answer).expect("accept_answer");

        let mut t = now;
        let mut connected = false;
        let mut server_dc: Option<ChannelId> = None;
        let mut server_vid: Option<(Mid, Pt)> = None;
        let mut client_got_dc = false;
        let mut sent_once = false;

        for _ in 0..80 {
            let mut to_server = Vec::new();
            let mut to_client = Vec::new();

            loop {
                match client.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_server.push(tx),
                    Output::Event(Event::ChannelData(cd)) => {
                        if cd.id == dc_id && cd.data == [0x11, 10, 0, 20, 0] {
                            client_got_dc = true;
                        }
                    }
                    Output::Event(_) => {}
                }
            }
            loop {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_client.push(tx),
                    Output::Event(Event::Connected) => connected = true,
                    Output::Event(Event::ChannelOpen(id, label)) if label == "ctrl" => {
                        server_dc = Some(id);
                    }
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Video => {
                        if let Some(pt) = pick_h264_pt(&mut server, m.mid) {
                            server_vid = Some((m.mid, pt));
                        }
                    }
                    Output::Event(_) => {}
                }
            }

            for tx in to_server {
                let _ = server.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_a,
                        destination: addr_b,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }
            for tx in to_client {
                let _ = client.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_b,
                        destination: addr_a,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }

            if connected && !sent_once && server_dc.is_some() && server_vid.is_some() {
                sent_once = true;
                let (mid, pt) = server_vid.unwrap();
                // Minimal Annex-B IDR NALU payload for RTP packetizer smoke test
                let fake_h264 = [0, 0, 0, 1, 0x67, 0x4d, 0x00, 0x1f, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84];
                if let Some(w) = server.writer(mid) {
                    w.write(pt, t, MediaTime::new(0, Frequency::NINETY_KHZ), &fake_h264[..])
                        .expect("write h264");
                }
                if let Some(mut ch) = server.channel(server_dc.unwrap()) {
                    ch.write(true, &[0x11, 10, 0, 20, 0]).expect("dc write");
                }
            }

            if client_got_dc && sent_once {
                break;
            }
            t += Duration::from_millis(10);
            let _ = client.handle_input(Input::Timeout(t));
            let _ = server.handle_input(Input::Timeout(t));
        }

        assert!(connected, "str0m peers should connect");
        assert!(server_vid.is_some(), "H.264 video PT should negotiate");
        assert!(sent_once && client_got_dc, "DataChannel + H264 write should succeed");
    }

    #[test]
    fn test_str0m_video_and_opus_audio_negotiation() {
        let now = Instant::now();
        let addr_a: SocketAddr = "127.0.0.1:41011".parse().unwrap();
        let addr_b: SocketAddr = "127.0.0.1:41012".parse().unwrap();

        let mut client = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_extension(6, Extension::PlayoutDelay)
            .build(now);
        let mut server = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_extension(6, Extension::PlayoutDelay)
            .enable_bwe(Some(Bitrate::mbps(3)))
            .set_ice_lite(true)
            .build(now);

        client.add_local_candidate(Candidate::host(addr_a, "udp").unwrap());
        server.add_local_candidate(Candidate::host(addr_b, "udp").unwrap());

        let mut ch = client.sdp_api();
        let _vid_mid = ch.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let _aud_mid = ch.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let (offer, pending) = ch.apply().expect("offer");
        let answer = server.sdp_api().accept_offer(offer).expect("accept_offer");
        let answer_sdp = answer.to_sdp_string();
        assert!(answer_sdp.contains("H264/90000"), "answer must include H264");
        assert!(answer_sdp.contains("opus/48000/2"), "answer must include Opus");
        client.sdp_api().accept_answer(pending, answer).expect("accept_answer");

        let mut t = now;
        let mut connected = false;
        let mut server_vid: Option<(Mid, Pt)> = None;
        let mut server_aud: Option<(Mid, Pt)> = None;

        for _ in 0..80 {
            let mut to_server = Vec::new();
            let mut to_client = Vec::new();
            loop {
                match client.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_server.push(tx),
                    Output::Event(_) => {}
                }
            }
            loop {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_client.push(tx),
                    Output::Event(Event::Connected) => connected = true,
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Video => {
                        server_vid = pick_h264_pt(&mut server, m.mid).map(|pt| (m.mid, pt));
                    }
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Audio => {
                        server_aud = pick_opus_pt(&mut server, m.mid).map(|pt| (m.mid, pt));
                    }
                    Output::Event(_) => {}
                }
            }
            for tx in to_server {
                let _ = server.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_a,
                        destination: addr_b,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }
            for tx in to_client {
                let _ = client.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_b,
                        destination: addr_a,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }
            if connected && server_vid.is_some() && server_aud.is_some() {
                let (amid, apt) = server_aud.unwrap();
                let fake_opus = [0xf8u8, 0xff, 0xfe];
                server
                    .writer(amid)
                    .unwrap()
                    .start_of_talkspurt(true)
                    .write(apt, t, MediaTime::new(0, Frequency::FORTY_EIGHT_KHZ), &fake_opus[..])
                    .expect("write opus");
                break;
            }
            t += Duration::from_millis(10);
            let _ = client.handle_input(Input::Timeout(t));
            let _ = server.handle_input(Input::Timeout(t));
        }

        assert!(connected, "dual-media peers should connect");
        assert!(server_vid.is_some() && server_aud.is_some(), "both H264 and Opus must negotiate");
    }

    #[test]
    fn test_delay_gradient_controller_backs_off_and_recovers() {
        let t0 = Instant::now();
        let mut dg = DelayGradientController::new(t0, true);
        assert_eq!(dg.on_rtt_sample(20, t0), 100);
        assert_eq!(dg.on_rtt_sample(22, t0 + Duration::from_millis(400)), 100);
        // Queue delay spike (>28ms) backs off
        let backed_off = dg.on_rtt_sample(55, t0 + Duration::from_millis(1000));
        assert_eq!(backed_off, 88);
        // Stable low RTT after cooldown recovers gradually
        assert_eq!(dg.on_rtt_sample(21, t0 + Duration::from_millis(2000)), 88);
        let recovered = dg.on_rtt_sample(21, t0 + Duration::from_millis(3200));
        assert!(recovered > backed_off && recovered <= 100);
    }

    #[test]
    fn test_delay_gradient_lan_tolerates_wifi_jitter() {
        let t0 = Instant::now();
        let mut dg = DelayGradientController::new(t0, false);
        assert_eq!(dg.on_rtt_sample(3, t0), 100);
        // Normal 2.4 GHz jitter (40-85ms) must NOT slash LAN bitrate
        assert_eq!(dg.on_rtt_sample(42, t0 + Duration::from_millis(600)), 100);
        assert_eq!(dg.on_rtt_sample(83, t0 + Duration::from_millis(1200)), 100);
        // Severe sustained spike (>120ms queue delay AND >=45ms gradient) backs off gently
        assert_eq!(dg.on_rtt_sample(210, t0 + Duration::from_millis(2000)), 92);
        // Recovers cleanly under moderate 45ms Wi-Fi RTT
        assert_eq!(dg.on_rtt_sample(45, t0 + Duration::from_millis(4200)), 97);
    }

    #[test]
    fn test_drain_rtc_outputs_flushes_multipacket_h264_and_opus_without_sleep() {
        let now = Instant::now();
        let addr_a: SocketAddr = "127.0.0.1:41021".parse().unwrap();
        let addr_b: SocketAddr = "127.0.0.1:41022".parse().unwrap();

        let mut client = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_extension(6, Extension::PlayoutDelay)
            .build(now);
        let mut server = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_extension(6, Extension::PlayoutDelay)
            .enable_bwe(Some(Bitrate::mbps(4)))
            .set_ice_lite(true)
            .build(now);
        server.bwe().set_bitrate(Bitrate::ZERO, Bitrate::mbps(6));

        client.add_local_candidate(Candidate::host(addr_a, "udp").unwrap());
        server.add_local_candidate(Candidate::host(addr_b, "udp").unwrap());

        let mut ch = client.sdp_api();
        let _vid_mid = ch.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let _aud_mid = ch.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let (offer, pending) = ch.apply().expect("offer");
        let answer = server.sdp_api().accept_offer(offer).expect("accept_offer");
        client.sdp_api().accept_answer(pending, answer).expect("accept_answer");

        let mut t = now;
        let mut connected = false;
        let mut server_vid: Option<(Mid, Pt)> = None;
        let mut server_aud: Option<(Mid, Pt)> = None;

        for _ in 0..80 {
            let mut to_server = Vec::new();
            let mut to_client = Vec::new();
            loop {
                match client.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_server.push(tx),
                    Output::Event(_) => {}
                }
            }
            loop {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_client.push(tx),
                    Output::Event(Event::Connected) => connected = true,
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Video => {
                        server_vid = pick_h264_pt(&mut server, m.mid).map(|pt| (m.mid, pt));
                    }
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Audio => {
                        server_aud = pick_opus_pt(&mut server, m.mid).map(|pt| (m.mid, pt));
                    }
                    Output::Event(_) => {}
                }
            }
            for tx in to_server {
                let _ = server.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_a,
                        destination: addr_b,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }
            for tx in to_client {
                let _ = client.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_b,
                        destination: addr_a,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }
            if connected && server_vid.is_some() && server_aud.is_some() {
                break;
            }
            t += Duration::from_millis(10);
            let _ = client.handle_input(Input::Timeout(t));
            let _ = server.handle_input(Input::Timeout(t));
        }

        assert!(connected && server_vid.is_some() && server_aud.is_some());
        let (vmid, vpt) = server_vid.unwrap();
        let (amid, apt) = server_aud.unwrap();

        // Build ~30 KB Annex-B H.264 IDR payload (~25 RTP packets)
        let mut fake_h264 = Vec::with_capacity(30_000);
        fake_h264.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x4d, 0x00, 0x1f]);
        fake_h264.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80]);
        fake_h264.extend_from_slice(&[0, 0, 0, 1, 0x65]);
        fake_h264.resize(30_000, 0x88);

        let write_now = Instant::now().max(t);
        server
            .writer(vmid)
            .unwrap()
            .write(vpt, write_now, MediaTime::new(0, Frequency::NINETY_KHZ), &fake_h264[..])
            .expect("write 30kb h264");
        let fake_opus = [0xf8u8, 0xff, 0xfe, 0x01, 0x02, 0x03];
        server
            .writer(amid)
            .unwrap()
            .start_of_talkspurt(true)
            .write(apt, write_now, MediaTime::new(0, Frequency::FORTY_EIGHT_KHZ), &fake_opus[..])
            .expect("write opus");

        // Drain using exact immediate-timeout logic from drain_rtc_outputs() with ZERO sleep
        const MAX_IMMEDIATE_STEPS: u32 = 48;
        let drain_pass = |srv: &mut Rtc, base_now: Instant| -> (u32, u32, Option<Instant>) {
            let mut immediate_steps = 0u32;
            let mut tx_count = 0u32;
            let mut last_step_at = base_now;
            let next_to = loop {
                match srv.poll_output().unwrap() {
                    Output::Timeout(timeout_at) => {
                        let cur = Instant::now().max(last_step_at);
                        if immediate_steps < MAX_IMMEDIATE_STEPS
                            && timeout_at <= cur + Duration::from_micros(250)
                        {
                            immediate_steps += 1;
                            let tick = cur.max(timeout_at);
                            last_step_at = tick;
                            srv.handle_input(Input::Timeout(tick))
                                .expect("immediate timeout step");
                            continue;
                        }
                        break Some(timeout_at);
                    }
                    Output::Transmit(_) => {
                        tx_count += 1;
                    }
                    Output::Event(_) => {}
                }
            };
            (tx_count, immediate_steps, next_to)
        };

        let (first_pass_tx, first_steps, mut next_timeout) = drain_pass(&mut server, write_now);
        println!(
            "[TEST] pass 1 immediate-timeout drain emitted {first_pass_tx} RTP packets in {first_steps} steps"
        );
        assert!(
            first_pass_tx >= 3,
            "Expected >=3 RTP packets flushed in pass 1 without sleep, got {first_pass_tx}"
        );

        let mut total_tx = first_pass_tx;
        let mut last_step_at = write_now;
        let deadline = write_now + Duration::from_millis(120);
        for _ in 0..64 {
            let Some(nt) = next_timeout else { break };
            if nt > deadline {
                break;
            }
            last_step_at = nt.max(last_step_at);
            server
                .handle_input(Input::Timeout(last_step_at))
                .expect("scheduled timeout step");
            let (tx_more, _steps, nt2) = drain_pass(&mut server, last_step_at);
            total_tx += tx_more;
            next_timeout = nt2;
            if total_tx >= 24 {
                break;
            }
        }
        println!("[TEST] total flushed within 120ms simulated time: {total_tx} RTP packets");
        assert!(
            total_tx >= 24,
            "Expected >=24 RTP packets flushed within 120ms simulated time, got {total_tx}"
        );
    }

    #[test]
    fn test_lan_null_pacer_flushes_30kb_frame_and_opus_in_one_pass() {
        let now = Instant::now();
        let addr_a: SocketAddr = "127.0.0.1:41031".parse().unwrap();
        let addr_b: SocketAddr = "127.0.0.1:41032".parse().unwrap();

        let mut client = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_extension(6, Extension::PlayoutDelay)
            .build(now);
        // No enable_bwe() => LAN NullPacer mode (0ms initial probe, immediate full-frame flush)
        let mut server = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_extension(6, Extension::PlayoutDelay)
            .set_ice_lite(true)
            .build(now);

        client.add_local_candidate(Candidate::host(addr_a, "udp").unwrap());
        server.add_local_candidate(Candidate::host(addr_b, "udp").unwrap());

        let mut ch = client.sdp_api();
        let _vid_mid = ch.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let _aud_mid = ch.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let (offer, pending) = ch.apply().expect("offer");
        let answer = server.sdp_api().accept_offer(offer).expect("accept_offer");
        client.sdp_api().accept_answer(pending, answer).expect("accept_answer");

        let mut t = now;
        let mut connected = false;
        let mut server_vid: Option<(Mid, Pt)> = None;
        let mut server_aud: Option<(Mid, Pt)> = None;

        for _ in 0..80 {
            let mut to_server = Vec::new();
            let mut to_client = Vec::new();
            loop {
                match client.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_server.push(tx),
                    Output::Event(_) => {}
                }
            }
            loop {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => to_client.push(tx),
                    Output::Event(Event::Connected) => connected = true,
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Video => {
                        server_vid = pick_h264_pt(&mut server, m.mid).map(|pt| (m.mid, pt));
                    }
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Audio => {
                        server_aud = pick_opus_pt(&mut server, m.mid).map(|pt| (m.mid, pt));
                    }
                    Output::Event(_) => {}
                }
            }
            for tx in to_server {
                let _ = server.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_a,
                        destination: addr_b,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }
            for tx in to_client {
                let _ = client.handle_input(Input::Receive(
                    t,
                    Receive {
                        proto: Protocol::Udp,
                        source: addr_b,
                        destination: addr_a,
                        contents: (&*tx.contents).try_into().unwrap(),
                    },
                ));
            }
            if connected && server_vid.is_some() && server_aud.is_some() {
                break;
            }
            t += Duration::from_millis(10);
            let _ = client.handle_input(Input::Timeout(t));
            let _ = server.handle_input(Input::Timeout(t));
        }

        assert!(connected && server_vid.is_some() && server_aud.is_some());
        let (vmid, vpt) = server_vid.unwrap();
        let (amid, apt) = server_aud.unwrap();

        let mut fake_h264 = Vec::with_capacity(30_000);
        fake_h264.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x4d, 0x00, 0x1f]);
        fake_h264.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80]);
        fake_h264.extend_from_slice(&[0, 0, 0, 1, 0x65]);
        fake_h264.resize(30_000, 0x88);

        let write_now = Instant::now().max(t);
        server
            .writer(vmid)
            .unwrap()
            .write(vpt, write_now, MediaTime::new(0, Frequency::NINETY_KHZ), &fake_h264[..])
            .expect("write 30kb h264");
        let fake_opus = [0xf8u8, 0xff, 0xfe, 0x01, 0x02, 0x03];
        server
            .writer(amid)
            .unwrap()
            .start_of_talkspurt(true)
            .write(apt, write_now, MediaTime::new(0, Frequency::FORTY_EIGHT_KHZ), &fake_opus[..])
            .expect("write opus");

        // NullPacer needs 1 immediate handle_input(Timeout) after write() to snapshot queues,
        // then drains every queued RTP packet in a single burst with zero sleep!
        let mut tx_count = 0u32;
        let mut timeout_steps = 0u32;
        let mut last_step_at = write_now;
        loop {
            match server.poll_output().unwrap() {
                Output::Timeout(timeout_at) => {
                    let cur = Instant::now().max(last_step_at);
                    if timeout_steps < 4 && timeout_at <= cur + Duration::from_micros(250) {
                        timeout_steps += 1;
                        let tick = cur.max(timeout_at);
                        last_step_at = tick;
                        server
                            .handle_input(Input::Timeout(tick))
                            .expect("null pacer immediate timeout");
                        continue;
                    }
                    break;
                }
                Output::Transmit(_) => tx_count += 1,
                Output::Event(_) => {}
            }
        }
        println!(
            "[TEST] LAN NullPacer flushed {tx_count} RTP packets in {timeout_steps} timeout step(s) with zero sleep"
        );
        assert!(
            tx_count >= 22,
            "Expected >=22 RTP packets flushed immediately by NullPacer, got {tx_count}"
        );
    }

    #[test]
    fn test_transient_udp_recv_error_classification() {
        assert!(is_transient_udp_recv_error(&std::io::Error::from(
            std::io::ErrorKind::ConnectionReset
        )));
        assert!(is_transient_udp_recv_error(&std::io::Error::from(
            std::io::ErrorKind::WouldBlock
        )));
        assert!(is_transient_udp_recv_error(
            &std::io::Error::from_raw_os_error(10054)
        ));
        assert!(!is_transient_udp_recv_error(&std::io::Error::from(
            std::io::ErrorKind::InvalidInput
        )));
    }

    #[test]
    fn test_pli_cooldown_blocks_bursts() {
        let t0 = Instant::now();
        assert!(should_accept_pli(None, t0));
        assert!(!should_accept_pli(Some(t0), t0 + Duration::from_millis(50)));
        assert!(!should_accept_pli(Some(t0), t0 + Duration::from_millis(149)));
        assert!(should_accept_pli(Some(t0), t0 + Duration::from_millis(180)));
    }
}
