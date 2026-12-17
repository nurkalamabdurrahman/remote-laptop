use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use tokio::sync::watch;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

use crate::input::get_cursor_pos;
use crate::protocol::{encode_cursor_sync, encode_screen_frame, encode_screen_patch};

#[derive(Clone)]
pub struct StreamControls {
    pub quality: Arc<AtomicU8>,
    pub max_fps: Arc<AtomicU8>,
    pub rtt_ms: Arc<AtomicU16>,
    pub has_client: Arc<AtomicBool>,
    pub force_keyframe: Arc<AtomicBool>,
    pub allow_screen: Arc<AtomicBool>,
    pub force_eco: Arc<AtomicBool>,
    pub wake_capture: Arc<AtomicBool>,
    pub keep_awake_always: Arc<AtomicBool>,
    pub frame_queued: Arc<AtomicBool>,
    pub in_flight_frames: Arc<AtomicU8>,
    pub is_wan_client: Arc<AtomicBool>,
}

impl StreamControls {
    pub fn new(default_quality: u8, max_fps: u8) -> Self {
        Self {
            quality: Arc::new(AtomicU8::new(default_quality)),
            max_fps: Arc::new(AtomicU8::new(max_fps)),
            rtt_ms: Arc::new(AtomicU16::new(20)),
            has_client: Arc::new(AtomicBool::new(false)),
            force_keyframe: Arc::new(AtomicBool::new(false)),
            allow_screen: Arc::new(AtomicBool::new(true)),
            force_eco: Arc::new(AtomicBool::new(false)),
            wake_capture: Arc::new(AtomicBool::new(false)),
            keep_awake_always: Arc::new(AtomicBool::new(true)),
            frame_queued: Arc::new(AtomicBool::new(false)),
            in_flight_frames: Arc::new(AtomicU8::new(0)),
            is_wan_client: Arc::new(AtomicBool::new(false)),
        }
    }
}

struct DxgiCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    staging_dims: (u32, u32),
    width: u32,
    height: u32,
}

impl DxgiCapturer {
    fn new() -> Result<Self, String> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

            let device = device.ok_or("No D3D11 device")?;
            let context = context.ok_or("No D3D11 context")?;
            let dxgi_device: IDXGIDevice = device.cast().map_err(|e| e.to_string())?;
            let adapter = dxgi_device.GetAdapter().map_err(|e| e.to_string())?;
            let output = adapter.EnumOutputs(0).map_err(|e| e.to_string())?;
            let output1: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
            let duplication = output1
                .DuplicateOutput(&device)
                .map_err(|e| format!("DuplicateOutput failed: {e}"))?;

            let desc = duplication.GetDesc();
            Ok(Self {
                device,
                context,
                duplication,
                staging: None,
                staging_dims: (0, 0),
                width: desc.ModeDesc.Width,
                height: desc.ModeDesc.Height,
            })
        }
    }

    fn capture_scaled_bgra(
        &mut self,
        timeout_ms: u32,
        scale_pct: u8,
        need_keyframe: bool,
        out_scaled: &mut Vec<u8>,
        x_lut: &mut Vec<usize>,
        lut_dims: &mut (u32, u32),
    ) -> Result<Option<(u32, u32, u32, u32)>, i32> {
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            if let Err(err) = self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
            {
                let code = err.code().0;
                if code == DXGI_ERROR_WAIT_TIMEOUT.0 {
                    return Ok(None);
                }
                return Err(code);
            }

            if frame_info.LastPresentTime == 0 && !need_keyframe {
                let _ = self.duplication.ReleaseFrame();
                return Ok(None);
            }

            let res_tex: Result<ID3D11Texture2D, _> = resource
                .ok_or(DXGI_ERROR_WAIT_TIMEOUT.0)
                .and_then(|r| r.cast::<ID3D11Texture2D>().map_err(|e| e.code().0));

            let tex = match res_tex {
                Ok(t) => t,
                Err(code) => {
                    let _ = self.duplication.ReleaseFrame();
                    return Err(code);
                }
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            self.width = desc.Width;
            self.height = desc.Height;

            if self.staging.is_none() || self.staging_dims != (desc.Width, desc.Height) {
                let mut staging_desc = desc;
                staging_desc.Usage = D3D11_USAGE_STAGING;
                staging_desc.BindFlags = 0;
                staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                staging_desc.MiscFlags = 0;
                staging_desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
                let mut st: Option<ID3D11Texture2D> = None;
                if let Err(e) = self.device.CreateTexture2D(&staging_desc, None, Some(&mut st)) {
                    let _ = self.duplication.ReleaseFrame();
                    return Err(e.code().0);
                }
                self.staging = st;
                self.staging_dims = (desc.Width, desc.Height);
            }

            let staging = self.staging.as_ref().unwrap();
            self.context.CopyResource(staging, &tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if let Err(e) = self
                .context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            {
                let _ = self.duplication.ReleaseFrame();
                return Err(e.code().0);
            }

            let src_w = self.width.max(1);
            let src_h = self.height.max(1);
            let (dst_w, dst_h) = compute_scaled_dims(src_w, src_h, scale_pct);
            if *lut_dims != (src_w, dst_w) {
                rebuild_x_lut(src_w, dst_w, x_lut);
                *lut_dims = (src_w, dst_w);
            }

            let total = (dst_w * dst_h * 4) as usize;
            if out_scaled.len() != total {
                out_scaled.resize(total, 0);
            }

            let src_ptr = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            if dst_w == src_w && dst_h == src_h {
                let row_bytes = (src_w * 4) as usize;
                for y in 0..src_h as usize {
                    let src_row = std::slice::from_raw_parts(src_ptr.add(y * pitch), row_bytes);
                    let dst_row = &mut out_scaled[y * row_bytes..(y + 1) * row_bytes];
                    dst_row.copy_from_slice(src_row);
                }
            } else {
                for y in 0..dst_h as usize {
                    let sy =
                        ((y as u64 * src_h as u64) / dst_h as u64).min(src_h as u64 - 1) as usize;
                    let src_row = std::slice::from_raw_parts(
                        src_ptr.add(sy * pitch) as *const [u8; 4],
                        src_w as usize,
                    );
                    let dst_row = std::slice::from_raw_parts_mut(
                        out_scaled.as_mut_ptr().add(y * dst_w as usize * 4) as *mut [u8; 4],
                        dst_w as usize,
                    );
                    for (dx, &sx) in x_lut.iter().enumerate() {
                        dst_row[dx] = src_row[sx];
                    }
                }
            }

            self.context.Unmap(staging, 0);
            let _ = self.duplication.ReleaseFrame();
            Ok(Some((src_w, src_h, dst_w, dst_h)))
        }
    }
}

fn compute_scaled_dims(src_w: u32, src_h: u32, scale_pct: u8) -> (u32, u32) {
    let raw_w = ((src_w as u64 * scale_pct as u64) / 100)
        .max(16)
        .min(src_w as u64) as u32;
    let raw_h = ((src_h as u64 * scale_pct as u64) / 100)
        .max(16)
        .min(src_h as u64) as u32;
    let dst_w = if raw_w > 16 { raw_w & !1 } else { raw_w };
    let dst_h = if raw_h > 16 { raw_h & !1 } else { raw_h };
    (dst_w.max(16), dst_h.max(16))
}

fn rebuild_x_lut(src_w: u32, dst_w: u32, x_lut: &mut Vec<usize>) {
    if x_lut.len() != dst_w as usize {
        x_lut.resize(dst_w as usize, 0);
    }
    for (x, slot) in x_lut.iter_mut().enumerate() {
        *slot = ((x as u64 * src_w as u64) / dst_w as u64).min(src_w as u64 - 1) as usize;
    }
}

fn downscale_bgra_into(
    full_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    scale_pct: u8,
    out_scaled: &mut Vec<u8>,
    x_lut: &mut Vec<usize>,
    lut_dims: &mut (u32, u32),
) -> (u32, u32) {
    let (dst_w, dst_h) = compute_scaled_dims(src_w, src_h, scale_pct);
    if *lut_dims != (src_w, dst_w) {
        rebuild_x_lut(src_w, dst_w, x_lut);
        *lut_dims = (src_w, dst_w);
    }
    let total = (dst_w * dst_h * 4) as usize;
    if out_scaled.len() != total {
        out_scaled.resize(total, 0);
    }
    if dst_w == src_w && dst_h == src_h {
        out_scaled.copy_from_slice(&full_bgra[..total]);
        return (dst_w, dst_h);
    }
    for y in 0..dst_h as usize {
        let sy = ((y as u64 * src_h as u64) / dst_h as u64).min(src_h as u64 - 1) as usize;
        let src_row_off = sy * src_w as usize * 4;
        let dst_row_off = y * dst_w as usize * 4;
        for (dx, &sx) in x_lut.iter().enumerate() {
            let si = src_row_off + sx * 4;
            let di = dst_row_off + dx * 4;
            out_scaled[di..di + 4].copy_from_slice(&full_bgra[si..si + 4]);
        }
    }
    (dst_w, dst_h)
}

fn capture_gdi_scaled_bgra(
    scale_pct: u8,
    full_scratch: &mut Vec<u8>,
    out_scaled: &mut Vec<u8>,
    x_lut: &mut Vec<usize>,
    lut_dims: &mut (u32, u32),
) -> Option<(u32, u32, u32, u32)> {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
        let h = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
        let old = SelectObject(mem_dc, bmp);

        let _ = BitBlt(mem_dc, 0, 0, w as i32, h as i32, screen_dc, 0, 0, SRCCOPY);

        let total = (w * h * 4) as usize;
        if full_scratch.len() != total {
            full_scratch.resize(total, 0);
        }

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        GetDIBits(
            mem_dc,
            bmp,
            0,
            h,
            Some(full_scratch.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);

        let (dst_w, dst_h) =
            downscale_bgra_into(full_scratch, w, h, scale_pct, out_scaled, x_lut, lut_dims);
        Some((w, h, dst_w, dst_h))
    }
}

fn scale_for_quality(quality: u8) -> (u8, bool) {
    if quality <= 40 {
        // ECO / HEMAT: 45% scale for lean WAN frames, no sharp full-res frame bloat
        (45, false)
    } else if quality <= 58 {
        // NORM: 60% scale for fast Wi-Fi video, optional sharp upgrade when idle
        (60, true)
    } else {
        // HD: 85% scale
        (85, true)
    }
}

fn find_dirty_rect_scaled(prev: &[u8], curr: &[u8], w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if prev.len() != curr.len() || curr.len() < expected || w == 0 || h == 0 {
        return Some((0, 0, w, h));
    }
    const TILE: u32 = 16;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    let mut ty = 0u32;
    while ty < h {
        let ty_end = (ty + TILE).min(h);
        let mut tx = 0u32;
        while tx < w {
            let tx_end = (tx + TILE).min(w);
            let mut dirty = false;
            let mut y = ty;
            while y < ty_end && !dirty {
                let row_base = (y * w) as usize;
                let mut x = tx;
                while x < tx_end {
                    let i = (row_base + x as usize) * 4;
                    if prev[i] != curr[i] || prev[i + 1] != curr[i + 1] || prev[i + 2] != curr[i + 2]
                    {
                        dirty = true;
                        break;
                    }
                    x += 2;
                }
                y += 2;
            }
            if dirty {
                min_x = min_x.min(tx);
                min_y = min_y.min(ty);
                max_x = max_x.max(tx_end);
                max_y = max_y.max(ty_end);
            }
            tx += TILE;
        }
        ty += TILE;
    }

    if min_x == u32::MAX {
        return None;
    }

    let rx = (min_x & !7).min(w);
    let ry = (min_y & !7).min(h);
    let rx2 = ((max_x + 7) & !7).min(w);
    let ry2 = ((max_y + 7) & !7).min(h);
    let rw = rx2.saturating_sub(rx);
    let rh = ry2.saturating_sub(ry);
    if rw == 0 || rh == 0 {
        return None;
    }
    Some((rx, ry, rw, rh))
}

fn encode_bgra_full_jpeg(
    bgra: &[u8],
    w: u32,
    h: u32,
    quality: u8,
    jpeg_scratch: &mut Vec<u8>,
) -> bool {
    let needed = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if w == 0 || h == 0 || bgra.len() < needed {
        return false;
    }
    jpeg_scratch.clear();
    let mut encoder = Encoder::new(jpeg_scratch, quality);
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    encoder
        .encode(&bgra[..needed], w as u16, h as u16, ColorType::Bgra)
        .is_ok()
}

fn encode_bgra_subrect_jpeg(
    bgra: &[u8],
    full_w: u32,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    quality: u8,
    sub_scratch: &mut Vec<u8>,
    jpeg_scratch: &mut Vec<u8>,
) -> bool {
    if rw == 0 || rh == 0 || rx + rw > full_w {
        return false;
    }
    let full_stride = (full_w * 4) as usize;
    let sub_stride = (rw * 4) as usize;
    let needed = sub_stride * rh as usize;
    if ((ry + rh) as usize).saturating_sub(1) * full_stride + ((rx + rw) as usize) * 4 > bgra.len()
    {
        return false;
    }
    if sub_scratch.len() != needed {
        sub_scratch.resize(needed, 0);
    }
    for row in 0..rh as usize {
        let src_off = (ry as usize + row) * full_stride + (rx as usize) * 4;
        let dst_off = row * sub_stride;
        sub_scratch[dst_off..dst_off + sub_stride]
            .copy_from_slice(&bgra[src_off..src_off + sub_stride]);
    }
    jpeg_scratch.clear();
    let mut encoder = Encoder::new(jpeg_scratch, quality);
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    encoder
        .encode(sub_scratch, rw as u16, rh as u16, ColorType::Bgra)
        .is_ok()
}

pub fn spawn_screen_worker(
    controls: StreamControls,
) -> (
    watch::Receiver<Arc<Vec<u8>>>,
    watch::Receiver<[u8; 5]>,
) {
    let initial_frame = Arc::new(Vec::new());
    let (frame_tx, frame_rx) = watch::channel(initial_frame);
    let (cursor_tx, cursor_rx) = watch::channel(encode_cursor_sync(0, 0));

    std::thread::Builder::new()
        .name("dxgi-capture".into())
        .spawn(move || {
            let mut dxgi = DxgiCapturer::new().ok();
            let mut curr_scaled = Vec::new();
            let mut prev_scaled = Vec::new();
            let mut prev_scaled_dims: (u32, u32) = (0, 0);
            let mut prev_desktop_dims: (u32, u32) = (0, 0);
            let mut x_lut: Vec<usize> = Vec::new();
            let mut lut_dims: (u32, u32) = (0, 0);
            let mut sub_scratch = Vec::new();
            let mut gdi_scratch = Vec::new();
            let mut jpeg_scratch = Vec::new();
            let mut last_cursor = (u16::MAX, u16::MAX);
            let mut last_change_at = Instant::now();
            let mut sharp_sent = false;
            let mut last_sent_was_full_lowres = false;
            let mut last_client_state = false;
            let mut was_paused = false;
            let mut motion_streak: u32 = 0;
            let mut last_power_state = (false, false);
            let mut last_power_refresh = Instant::now();
            let mut last_dxgi_retry = Instant::now();
            let mut last_cursor_tx = Instant::now() - Duration::from_secs(1);

            loop {
                let has_client = controls.has_client.load(Ordering::Relaxed);
                let want_sys = controls.keep_awake_always.load(Ordering::Relaxed) || has_client;
                let want_disp = has_client && controls.allow_screen.load(Ordering::Relaxed);
                if (want_sys, want_disp) != last_power_state
                    || (want_sys && last_power_refresh.elapsed() >= Duration::from_secs(30))
                {
                    crate::input::set_power_keep_awake(want_sys, want_disp);
                    last_power_state = (want_sys, want_disp);
                    last_power_refresh = Instant::now();
                }

                if !has_client {
                    last_client_state = false;
                    motion_streak = 0;
                    std::thread::sleep(Duration::from_millis(80));
                    continue;
                }

                let just_connected = !last_client_state;
                last_client_state = true;
                if just_connected {
                    crate::input::nudge_display_wake();
                }

                let cur_pos = get_cursor_pos();
                if cur_pos != last_cursor && last_cursor_tx.elapsed() >= Duration::from_millis(33) {
                    last_cursor = cur_pos;
                    last_cursor_tx = Instant::now();
                    let _ = cursor_tx.send(encode_cursor_sync(cur_pos.0, cur_pos.1));
                }

                let allow_screen = controls.allow_screen.load(Ordering::Relaxed);
                let raw_max_fps = controls.max_fps.load(Ordering::Relaxed).min(60);
                if !allow_screen || raw_max_fps == 0 {
                    was_paused = true;
                    motion_streak = 0;
                    std::thread::sleep(Duration::from_millis(60));
                    continue;
                }

                let force_eco = controls.force_eco.load(Ordering::Relaxed);
                let is_wan = controls.is_wan_client.load(Ordering::Relaxed);
                let rtt = controls.rtt_ms.load(Ordering::Relaxed);
                let max_in_flight: u8 = if rtt > 220 { 1 } else { 2 };

                // Sliding-window pacing: allow up to 2 lean frames in flight on WAN/LAN without
                // overwriting an unread watch slot, doubling throughput while preventing bufferbloat.
                if controls.frame_queued.load(Ordering::Acquire)
                    || controls.in_flight_frames.load(Ordering::Acquire) >= max_in_flight
                {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }

                let mut eff_max_fps = if rtt > 180 {
                    raw_max_fps.min(16)
                } else {
                    raw_max_fps
                };
                if force_eco {
                    eff_max_fps = eff_max_fps.min(18);
                }
                let frame_budget = Duration::from_millis((1000 / eff_max_fps.max(1) as u64).max(16));
                let loop_start = Instant::now();

                let cfg_quality = controls.quality.load(Ordering::Relaxed).clamp(25, 95);
                let (base_scale, allow_sharp) = scale_for_quality(cfg_quality);
                let (mut scale_pct, mut eff_quality, mut allow_sharp_now) = if rtt > 180 {
                    (38u8, 28u8, false)
                } else if is_wan && cfg_quality <= 40 {
                    (45u8, cfg_quality.min(32), false)
                } else {
                    (base_scale, cfg_quality, allow_sharp)
                };
                if force_eco {
                    scale_pct = scale_pct.min(45);
                    eff_quality = eff_quality.min(32);
                    allow_sharp_now = false;
                }
                if motion_streak >= 3 {
                    eff_quality = eff_quality.saturating_sub(4).max(26);
                }

                let force_kf = controls.force_keyframe.load(Ordering::Relaxed);
                let need_keyframe = just_connected || was_paused || force_kf;
                was_paused = false;

                let mut captured_quad: Option<(u32, u32, u32, u32)> = None;
                let mut got_new_pixels = false;

                if let Some(cap) = dxgi.as_mut() {
                    match cap.capture_scaled_bgra(
                        16,
                        scale_pct,
                        need_keyframe,
                        &mut curr_scaled,
                        &mut x_lut,
                        &mut lut_dims,
                    ) {
                        Ok(Some(dims)) => {
                            captured_quad = Some(dims);
                            got_new_pixels = true;
                        }
                        Ok(None) => {}
                        Err(code) => {
                            if code == DXGI_ERROR_ACCESS_LOST.0 {
                                dxgi = DxgiCapturer::new().ok();
                            } else {
                                dxgi = None;
                                last_dxgi_retry = Instant::now();
                            }
                        }
                    }
                } else {
                    if let Some(dims) = capture_gdi_scaled_bgra(
                        scale_pct,
                        &mut gdi_scratch,
                        &mut curr_scaled,
                        &mut x_lut,
                        &mut lut_dims,
                    ) {
                        captured_quad = Some(dims);
                        got_new_pixels = true;
                    }
                    if dxgi.is_none() && last_dxgi_retry.elapsed() >= Duration::from_secs(3) {
                        last_dxgi_retry = Instant::now();
                        dxgi = DxgiCapturer::new().ok();
                    }
                }

                // Static desktop keyframe fallback so initial/resumed frames appear immediately
                if !got_new_pixels && need_keyframe {
                    if let Some(dims) = capture_gdi_scaled_bgra(
                        scale_pct,
                        &mut gdi_scratch,
                        &mut curr_scaled,
                        &mut x_lut,
                        &mut lut_dims,
                    ) {
                        captured_quad = Some(dims);
                        got_new_pixels = true;
                    } else if !prev_scaled.is_empty() && prev_desktop_dims != (0, 0) {
                        curr_scaled.resize(prev_scaled.len(), 0);
                        curr_scaled.copy_from_slice(&prev_scaled);
                        captured_quad = Some((
                            prev_desktop_dims.0,
                            prev_desktop_dims.1,
                            prev_scaled_dims.0,
                            prev_scaled_dims.1,
                        ));
                        got_new_pixels = true;
                    }
                }

                let mut frame_sent_this_tick = false;
                if got_new_pixels {
                    if let Some((src_w, src_h, dst_w, dst_h)) = captured_quad {
                        prev_desktop_dims = (src_w, src_h);

                        if need_keyframe
                            || prev_scaled_dims != (dst_w, dst_h)
                            || prev_scaled.len() != curr_scaled.len()
                        {
                            if encode_bgra_full_jpeg(
                                &curr_scaled,
                                dst_w,
                                dst_h,
                                eff_quality,
                                &mut jpeg_scratch,
                            ) {
                                let packet =
                                    encode_screen_frame(src_w as u16, src_h as u16, &jpeg_scratch);
                                controls.frame_queued.store(true, Ordering::Release);
                                let _ = frame_tx.send(Arc::new(packet));
                                frame_sent_this_tick = true;
                                controls.force_keyframe.store(false, Ordering::Relaxed);
                            }
                            std::mem::swap(&mut prev_scaled, &mut curr_scaled);
                            prev_scaled_dims = (dst_w, dst_h);
                            last_change_at = Instant::now();
                            sharp_sent = false;
                            last_sent_was_full_lowres = allow_sharp_now;
                        } else if let Some((srx, sry, srw, srh)) =
                            find_dirty_rect_scaled(&prev_scaled, &curr_scaled, dst_w, dst_h)
                        {
                            motion_streak = motion_streak.saturating_add(1);
                            last_change_at = Instant::now();
                            let area_pct = (srw as u64 * srh as u64) * 100
                                / (dst_w as u64 * dst_h as u64).max(1);

                            if area_pct < 60 {
                                if encode_bgra_subrect_jpeg(
                                    &curr_scaled,
                                    dst_w,
                                    srx,
                                    sry,
                                    srw,
                                    srh,
                                    eff_quality,
                                    &mut sub_scratch,
                                    &mut jpeg_scratch,
                                ) {
                                    let rx = ((srx as u64 * src_w as u64) / dst_w as u64)
                                        .min(src_w as u64 - 1) as u16;
                                    let ry = ((sry as u64 * src_h as u64) / dst_h as u64)
                                        .min(src_h as u64 - 1) as u16;
                                    let rw = (((srw as u64 * src_w as u64) + dst_w as u64 - 1)
                                        / dst_w as u64)
                                        .max(1)
                                        .min(src_w as u64 - rx as u64)
                                        as u16;
                                    let rh = (((srh as u64 * src_h as u64) + dst_h as u64 - 1)
                                        / dst_h as u64)
                                        .max(1)
                                        .min(src_h as u64 - ry as u64)
                                        as u16;

                                    let packet = encode_screen_patch(
                                        rx,
                                        ry,
                                        rw,
                                        rh,
                                        src_w as u16,
                                        src_h as u16,
                                        &jpeg_scratch,
                                    );
                                    controls.frame_queued.store(true, Ordering::Release);
                                    let _ = frame_tx.send(Arc::new(packet));
                                    frame_sent_this_tick = true;
                                }
                                sharp_sent = true;
                                last_sent_was_full_lowres = false;
                            } else {
                                if encode_bgra_full_jpeg(
                                    &curr_scaled,
                                    dst_w,
                                    dst_h,
                                    eff_quality,
                                    &mut jpeg_scratch,
                                ) {
                                    let packet = encode_screen_frame(
                                        src_w as u16,
                                        src_h as u16,
                                        &jpeg_scratch,
                                    );
                                    controls.frame_queued.store(true, Ordering::Release);
                                    let _ = frame_tx.send(Arc::new(packet));
                                    frame_sent_this_tick = true;
                                }
                                sharp_sent = false;
                                last_sent_was_full_lowres = allow_sharp_now;
                            }
                            std::mem::swap(&mut prev_scaled, &mut curr_scaled);
                        } else {
                            motion_streak = 0;
                        }
                    }
                } else {
                    motion_streak = 0;
                }

                if !frame_sent_this_tick
                    && motion_streak == 0
                    && last_sent_was_full_lowres
                    && !sharp_sent
                    && !prev_scaled.is_empty()
                    && prev_desktop_dims != (0, 0)
                    && prev_scaled_dims != (0, 0)
                    && last_change_at.elapsed() >= Duration::from_millis(1200)
                {
                    let sharp_q = (eff_quality + 18).min(78);
                    sharp_sent = true;
                    last_sent_was_full_lowres = false;
                    if encode_bgra_full_jpeg(
                        &prev_scaled,
                        prev_scaled_dims.0,
                        prev_scaled_dims.1,
                        sharp_q,
                        &mut jpeg_scratch,
                    ) {
                        let packet = encode_screen_frame(
                            prev_desktop_dims.0 as u16,
                            prev_desktop_dims.1 as u16,
                            &jpeg_scratch,
                        );
                        controls.in_flight_frames.fetch_add(1, Ordering::AcqRel);
                        let _ = frame_tx.send(Arc::new(packet));
                        frame_sent_this_tick = true;
                    }
                }

                // Only pace when a frame was actually emitted; on idle ticks return immediately
                // to AcquireNextFrame so motion wakes up without artificial sleep delay.
                if frame_sent_this_tick {
                    while loop_start.elapsed() < frame_budget {
                        if controls.wake_capture.swap(false, Ordering::Relaxed)
                            || controls.force_keyframe.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        let rem = frame_budget.saturating_sub(loop_start.elapsed());
                        std::thread::sleep(rem.min(Duration::from_millis(8)));
                    }
                }
            }
        })
        .expect("Failed to spawn dxgi-capture thread");

    (frame_rx, cursor_rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scaled_diff_and_bgra_jpeg_encode() {
        let w = 640u32;
        let h = 360u32;
        let mut prev = vec![20u8; (w * h * 4) as usize];
        let mut curr = prev.clone();

        for y in 40..140 {
            for x in 80..180 {
                let i = ((y * w + x) * 4) as usize;
                curr[i] = 200;
                curr[i + 1] = 120;
                curr[i + 2] = 60;
                curr[i + 3] = 255;
            }
        }

        let rect = find_dirty_rect_scaled(&prev, &curr, w, h).expect("dirty rect expected");
        assert!(rect.0 <= 80 && rect.1 <= 40);
        assert!(rect.0 + rect.2 >= 180 && rect.1 + rect.3 >= 140);

        let mut jpeg = Vec::new();
        assert!(encode_bgra_full_jpeg(&curr, w, h, 34, &mut jpeg));
        assert!(jpeg.len() > 200);
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);

        prev.copy_from_slice(&curr);
        assert_eq!(find_dirty_rect_scaled(&prev, &curr, w, h), None);
    }
}
