use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use tokio::sync::{broadcast, watch};
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

use crate::h264::{GpuNv12Converter, MfH264Encoder};
use crate::input::get_cursor_pos;
use crate::protocol::{
    encode_cursor_shape, encode_cursor_sync, encode_h264_frame, encode_screen_frame,
    encode_screen_patch, encode_screen_patch_batch,
};

pub struct ScreenWorkerChannels {
    pub frame_rx: watch::Receiver<Arc<Vec<u8>>>,
    pub cursor_rx: watch::Receiver<[u8; 5]>,
    pub cursor_shape_rx: watch::Receiver<Arc<Vec<u8>>>,
    pub rtc_video_tx: broadcast::Sender<Arc<H264Sample>>,
}

pub fn compute_adaptive_fps_cap(encode_ewma_ms: f32) -> u8 {
    if encode_ewma_ms <= 2.0 {
        return 60;
    }
    ((900.0 / encode_ewma_ms).floor() as u32).clamp(15, 60) as u8
}

pub fn fold_encode_ewma(prev_ms: f32, sample_us: u32) -> f32 {
    let sample_ms = ((sample_us as f32) / 1000.0).min(45.0);
    prev_ms * 0.70 + sample_ms * 0.30
}

pub fn should_schedule_async_flush(is_async: bool, encode_ok: bool) -> bool {
    is_async && encode_ok
}

pub fn is_h264_in_cooldown(retry_after_ms: u64, now_ms: u64) -> bool {
    retry_after_ms > 0 && now_ms < retry_after_ms
}

pub fn compute_target_bitrate(base_br: u32, min_br: u32, bwe_now: u32, bwe_scale_pct: u8) -> u32 {
    let dg_br = ((base_br as u64 * bwe_scale_pct.clamp(45, 100) as u64) / 100) as u32;
    let mut target = base_br.min(dg_br);
    if bwe_now > 0 {
        let safe_bwe = ((bwe_now as u64 * 85) / 100) as u32;
        target = target.min(safe_bwe);
    }
    target.max(min_br.min(base_br))
}

#[allow(dead_code)]
#[derive(Clone)]
pub struct H264Sample {
    pub data: Vec<u8>,
    pub is_idr: bool,
    pub ts_90k: u64,
    pub width: u16,
    pub height: u16,
    pub desktop_w: u16,
    pub desktop_h: u16,
}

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
    pub use_h264: Arc<AtomicBool>,
    pub rtc_active: Arc<AtomicBool>,
    pub bwe_bitrate_bps: Arc<AtomicU32>,
    pub bwe_scale_pct: Arc<AtomicU8>,
    pub last_blt_us: Arc<AtomicU32>,
    pub last_encode_us: Arc<AtomicU32>,
    pub encode_seq: Arc<AtomicU32>,
    pub last_bitrate_kbps: Arc<AtomicU16>,
    pub max_client_w: Arc<AtomicU16>,
    pub max_client_h: Arc<AtomicU16>,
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
            use_h264: Arc::new(AtomicBool::new(false)),
            rtc_active: Arc::new(AtomicBool::new(false)),
            bwe_bitrate_bps: Arc::new(AtomicU32::new(0)),
            bwe_scale_pct: Arc::new(AtomicU8::new(100)),
            last_blt_us: Arc::new(AtomicU32::new(0)),
            last_encode_us: Arc::new(AtomicU32::new(0)),
            encode_seq: Arc::new(AtomicU32::new(0)),
            last_bitrate_kbps: Arc::new(AtomicU16::new(0)),
            max_client_w: Arc::new(AtomicU16::new(0)),
            max_client_h: Arc::new(AtomicU16::new(0)),
        }
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn convert_dxgi_pointer_to_rgba(
    shape_type: u32,
    w: u32,
    h: u32,
    pitch: u32,
    raw: &[u8],
) -> Option<(u16, u16, Vec<u8>)> {
    if w == 0 || h == 0 || pitch == 0 {
        return None;
    }
    let real_h = if shape_type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        h / 2
    } else {
        h
    };
    if real_h == 0 {
        return None;
    }

    let mut rgba = vec![0u8; (w * real_h * 4) as usize];
    if shape_type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
        let row_bytes = (w * 4) as usize;
        for y in 0..real_h as usize {
            let src_off = y * pitch as usize;
            if src_off + row_bytes > raw.len() {
                break;
            }
            for x in 0..w as usize {
                let si = src_off + x * 4;
                let di = (y * w as usize + x) * 4;
                rgba[di] = raw[si + 2];
                rgba[di + 1] = raw[si + 1];
                rgba[di + 2] = raw[si];
                rgba[di + 3] = raw[si + 3];
            }
        }
    } else if shape_type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
        let row_bytes = (w * 4) as usize;
        for y in 0..real_h as usize {
            let src_off = y * pitch as usize;
            if src_off + row_bytes > raw.len() {
                break;
            }
            for x in 0..w as usize {
                let si = src_off + x * 4;
                let di = (y * w as usize + x) * 4;
                if raw[si + 3] == 0 {
                    rgba[di] = raw[si + 2];
                    rgba[di + 1] = raw[si + 1];
                    rgba[di + 2] = raw[si];
                    rgba[di + 3] = 255;
                } else {
                    // XOR/masked pixel -> visible white stroke with slight opacity
                    rgba[di] = 255;
                    rgba[di + 1] = 255;
                    rgba[di + 2] = 255;
                    rgba[di + 3] = 220;
                }
            }
        }
    } else if shape_type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        let xor_base = real_h as usize * pitch as usize;
        let mut inverted = vec![false; (w * real_h) as usize];
        for y in 0..real_h as usize {
            for x in 0..w as usize {
                let byte_i = x / 8;
                let bit = 7 - (x % 8);
                let and_off = y * pitch as usize + byte_i;
                let xor_off = xor_base + y * pitch as usize + byte_i;
                if and_off >= raw.len() || xor_off >= raw.len() {
                    continue;
                }
                let and_bit = (raw[and_off] >> bit) & 1;
                let xor_bit = (raw[xor_off] >> bit) & 1;
                let di = (y * w as usize + x) * 4;
                match (and_bit, xor_bit) {
                    (0, 0) => {
                        rgba[di] = 0;
                        rgba[di + 1] = 0;
                        rgba[di + 2] = 0;
                        rgba[di + 3] = 255;
                    }
                    (0, 1) => {
                        rgba[di] = 255;
                        rgba[di + 1] = 255;
                        rgba[di + 2] = 255;
                        rgba[di + 3] = 255;
                    }
                    (1, 0) => {
                        // transparent
                    }
                    _ => {
                        // Inverted pixel (Windows I-beam cursor) -> white + dark halo
                        rgba[di] = 255;
                        rgba[di + 1] = 255;
                        rgba[di + 2] = 255;
                        rgba[di + 3] = 255;
                        inverted[y * w as usize + x] = true;
                    }
                }
            }
        }
        for y in 0..real_h as usize {
            for x in 0..w as usize {
                let idx = y * w as usize + x;
                if rgba[idx * 4 + 3] != 0 {
                    continue;
                }
                let mut near_inv = false;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = x as i32 + dx;
                        let ny = y as i32 + dy;
                        if nx >= 0
                            && ny >= 0
                            && (nx as u32) < w
                            && (ny as u32) < real_h
                            && inverted[ny as usize * w as usize + nx as usize]
                        {
                            near_inv = true;
                            break;
                        }
                    }
                    if near_inv {
                        break;
                    }
                }
                if near_inv {
                    rgba[idx * 4] = 0;
                    rgba[idx * 4 + 1] = 0;
                    rgba[idx * 4 + 2] = 0;
                    rgba[idx * 4 + 3] = 230;
                }
            }
        }
    } else {
        return None;
    }

    if w <= 64 && real_h <= 64 {
        return Some((w as u16, real_h as u16, rgba));
    }

    let scale = (64.0 / w as f32).min(64.0 / real_h as f32);
    let out_w = ((w as f32 * scale).round() as u32).clamp(1, 64);
    let out_h = ((real_h as f32 * scale).round() as u32).clamp(1, 64);
    let mut small = vec![0u8; (out_w * out_h * 4) as usize];
    for dy in 0..out_h as usize {
        let sy = ((dy as u64 * real_h as u64) / out_h as u64).min(real_h as u64 - 1) as usize;
        for dx in 0..out_w as usize {
            let sx = ((dx as u64 * w as u64) / out_w as u64).min(w as u64 - 1) as usize;
            let si = (sy * w as usize + sx) * 4;
            let di = (dy * out_w as usize + dx) * 4;
            small[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
        }
    }
    Some((out_w as u16, out_h as u16, small))
}

struct DxgiCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    staging_dims: (u32, u32),
    pointer_buf: Vec<u8>,
    last_pointer_hash: u64,
    width: u32,
    height: u32,
}

impl DxgiCapturer {
    fn new() -> Result<Self, String> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let res = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            );
            if res.is_err() {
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
            }

            let device = device.ok_or("No D3D11 device")?;
            let context = context.ok_or("No D3D11 context")?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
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
                pointer_buf: Vec::new(),
                last_pointer_hash: 0,
                width: desc.ModeDesc.Width,
                height: desc.ModeDesc.Height,
            })
        }
    }

    unsafe fn maybe_update_pointer_shape(
        &mut self,
        frame_info: &DXGI_OUTDUPL_FRAME_INFO,
        cursor_shape_tx: &watch::Sender<Arc<Vec<u8>>>,
    ) {
        let req_bytes = frame_info.PointerShapeBufferSize as usize;
        if req_bytes == 0 || req_bytes > 1_048_576 {
            return;
        }
        if self.pointer_buf.len() < req_bytes {
            self.pointer_buf.resize(req_bytes, 0);
        }
        let mut out_req: u32 = 0;
        let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        if self
            .duplication
            .GetFramePointerShape(
                self.pointer_buf.len() as u32,
                self.pointer_buf.as_mut_ptr() as *mut _,
                &mut out_req,
                &mut shape_info,
            )
            .is_err()
        {
            return;
        }
        let valid_len = (out_req as usize).min(self.pointer_buf.len());
        let Some((cw, ch, rgba)) = convert_dxgi_pointer_to_rgba(
            shape_info.Type,
            shape_info.Width,
            shape_info.Height,
            shape_info.Pitch,
            &self.pointer_buf[..valid_len],
        ) else {
            return;
        };
        let scale_x = cw as f32 / shape_info.Width.max(1) as f32;
        let real_h = if shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
            (shape_info.Height / 2).max(1)
        } else {
            shape_info.Height.max(1)
        };
        let scale_y = ch as f32 / real_h as f32;
        let hot_x = ((shape_info.HotSpot.x.max(0) as f32 * scale_x).round() as u16).min(cw - 1);
        let hot_y = ((shape_info.HotSpot.y.max(0) as f32 * scale_y).round() as u16).min(ch - 1);
        let pkt = encode_cursor_shape(cw, ch, hot_x, hot_y, &rgba);
        let hash = fnv1a_64(&pkt);
        if hash != self.last_pointer_hash {
            self.last_pointer_hash = hash;
            let _ = cursor_shape_tx.send(Arc::new(pkt));
        }
    }

    fn capture_gpu_bgra_with<F, T>(
        &mut self,
        timeout_ms: u32,
        need_keyframe: bool,
        cursor_shape_tx: &watch::Sender<Arc<Vec<u8>>>,
        f: F,
    ) -> Result<Option<(T, u8, Option<(u32, u32, u32, u32)>)>, i32>
    where
        F: FnOnce(&ID3D11Device, &ID3D11DeviceContext, &ID3D11Texture2D, u32, u32) -> T,
    {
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

            if frame_info.PointerShapeBufferSize > 0 {
                self.maybe_update_pointer_shape(&frame_info, cursor_shape_tx);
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
            let w = desc.Width.max(1);
            let h = desc.Height.max(1);
            self.width = w;
            self.height = h;

            let dirty_area_pct: u8 = if need_keyframe { 100 } else { 50 };
            let dirty_bbox: Option<(u32, u32, u32, u32)> = None;

            let out = f(&self.device, &self.context, &tex, w, h);
            drop(tex);
            let _ = self.duplication.ReleaseFrame();
            Ok(Some((out, dirty_area_pct, dirty_bbox)))
        }
    }

    fn capture_scaled_bgra(
        &mut self,
        timeout_ms: u32,
        scale_pct: u8,
        need_keyframe: bool,
        prev_scaled: &[u8],
        prev_scaled_dims: (u32, u32),
        out_scaled: &mut Vec<u8>,
        row_scratch: &mut Vec<u8>,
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

            let src_w = self.width.max(1);
            let src_h = self.height.max(1);
            let (dst_w, dst_h) = compute_scaled_dims(src_w, src_h, scale_pct);
            if *lut_dims != (src_w, dst_w) {
                rebuild_x_lut(src_w, dst_w, x_lut);
                *lut_dims = (src_w, dst_w);
            }

            let total = (dst_w * dst_h * 4) as usize;
            let mut partial_y_range: Option<(usize, usize)> = None;
            if !need_keyframe
                && prev_scaled_dims == (dst_w, dst_h)
                && prev_scaled.len() == total
                && frame_info.TotalMetadataBufferSize > 0
            {
                let mut rects = [RECT::default(); 32];
                let mut req_bytes: u32 = 0;
                let buf_bytes = (rects.len() * size_of::<RECT>()) as u32;
                if self
                    .duplication
                    .GetFrameDirtyRects(buf_bytes, rects.as_mut_ptr(), &mut req_bytes)
                    .is_ok()
                {
                    let count =
                        ((req_bytes as usize) / size_of::<RECT>()).min(rects.len());
                    if count > 0 {
                        let mut area: u64 = 0;
                        let mut min_sy = src_h as i32;
                        let mut max_sy = 0i32;
                        for r in &rects[..count] {
                            let rw = (r.right - r.left).max(0) as u64;
                            let rh = (r.bottom - r.top).max(0) as u64;
                            area += rw * rh;
                            min_sy = min_sy.min(r.top.max(0));
                            max_sy = max_sy.max(r.bottom.min(src_h as i32));
                        }
                        let full_area = (src_w as u64 * src_h as u64).max(1);
                        if area * 100 < full_area * 45 && max_sy > min_sy {
                            let dy0 = ((min_sy as u64 * dst_h as u64) / src_h as u64) as usize;
                            let dy1 = ((((max_sy as u64 * dst_h as u64) + src_h as u64 - 1)
                                / src_h as u64) as usize)
                                .min(dst_h as usize);
                            if dy1 > dy0 {
                                partial_y_range = Some((dy0, dy1));
                            }
                        }
                    }
                }
            }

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

            let src_ptr = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            let row_bytes = (src_w * 4) as usize;
            if out_scaled.len() != total {
                out_scaled.resize(total, 0);
            }
            let (y_start, y_end) = if let Some((dy0, dy1)) = partial_y_range {
                out_scaled.copy_from_slice(prev_scaled);
                (dy0, dy1)
            } else {
                (0usize, dst_h as usize)
            };

            if dst_w == src_w && dst_h == src_h {
                for y in y_start..y_end {
                    let src_row = std::slice::from_raw_parts(src_ptr.add(y * pitch), row_bytes);
                    let dst_row = &mut out_scaled[y * row_bytes..(y + 1) * row_bytes];
                    dst_row.copy_from_slice(src_row);
                }
            } else {
                // Burst sequential memcpy of each sampled row from uncached GPU staging into L1
                // before LUT downsampling avoids repeated write-combined stalls on Celeron CPUs.
                if row_scratch.len() != row_bytes {
                    row_scratch.resize(row_bytes, 0);
                }
                for y in y_start..y_end {
                    let sy =
                        ((y as u64 * src_h as u64) / dst_h as u64).min(src_h as u64 - 1) as usize;
                    let src_row = std::slice::from_raw_parts(src_ptr.add(sy * pitch), row_bytes);
                    row_scratch.copy_from_slice(src_row);
                    let row_px = std::slice::from_raw_parts(
                        row_scratch.as_ptr() as *const [u8; 4],
                        src_w as usize,
                    );
                    let dst_row = std::slice::from_raw_parts_mut(
                        out_scaled.as_mut_ptr().add(y * dst_w as usize * 4) as *mut [u8; 4],
                        dst_w as usize,
                    );
                    for (dx, &sx) in x_lut.iter().enumerate() {
                        dst_row[dx] = row_px[sx];
                    }
                }
            }

            self.context.Unmap(staging, 0);
            let _ = self.duplication.ReleaseFrame();
            Ok(Some((src_w, src_h, dst_w, dst_h)))
        }
    }
}

#[allow(dead_code)]
pub fn apply_viewport_cap(dst_w: u32, dst_h: u32, max_w: u16, max_h: u16) -> (u32, u32) {
    if max_w == 0 && max_h == 0 {
        return ((dst_w & !1).max(16), (dst_h & !1).max(16));
    }
    let cap_w = if max_w > 0 { (max_w as u32).max(480) } else { u32::MAX };
    let cap_h = if max_h > 0 { (max_h as u32).max(270) } else { u32::MAX };
    if dst_w <= cap_w && dst_h <= cap_h {
        return ((dst_w & !1).max(16), (dst_h & !1).max(16));
    }
    let scale_w = (cap_w as f64) / (dst_w.max(1) as f64);
    let scale_h = (cap_h as f64) / (dst_h.max(1) as f64);
    let scale = scale_w.min(scale_h);
    let w = ((dst_w as f64 * scale).round() as u32 & !1).max(16).min(dst_w);
    let h = ((dst_h as f64 * scale).round() as u32 & !1).max(16).min(dst_h);
    (w, h)
}

fn compute_scaled_dims(src_w: u32, src_h: u32, scale_pct: u8) -> (u32, u32) {
    if scale_pct >= 100 {
        return ((src_w & !1).max(16), (src_h & !1).max(16));
    }
    let raw_w = ((src_w as u64 * scale_pct as u64) / 100)
        .max(16)
        .min(src_w as u64) as u32;
    let raw_h = ((src_h as u64 * scale_pct as u64) / 100)
        .max(16)
        .min(src_h as u64) as u32;
    let dst_w = if raw_w > 16 { raw_w & !3 } else { raw_w };
    let dst_h = if raw_h > 16 { raw_h & !3 } else { raw_h };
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamTier {
    UltraEco,
    Eco,
    Norm,
    Hd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TierProfile {
    pub tier: StreamTier,
    pub max_fps: u8,
    pub max_in_flight: u8,
    pub h264_scale_pct: u8,
    pub h264_bitrate: u32,
    pub jpeg_scale_pct: u8,
    pub jpeg_idle_quality: u8,
    pub jpeg_motion_quality: u8,
    pub jpeg_slow_quality: u8,
    pub jpeg_sharp_quality: u8,
    pub slow_encode_threshold_ms: u64,
    pub allow_rtt_throttle: bool,
}

#[allow(dead_code)]
pub fn scale_bitrate_for_dims(
    base_bitrate: u32,
    raw_w: u32,
    raw_h: u32,
    dst_w: u32,
    dst_h: u32,
    min_bitrate: u32,
) -> u32 {
    let raw_area = (raw_w as u64).saturating_mul(raw_h as u64).max(1);
    let dst_area = (dst_w as u64).saturating_mul(dst_h as u64).max(1);
    if dst_area >= raw_area {
        return base_bitrate;
    }
    let scaled = ((base_bitrate as u64).saturating_mul(dst_area) / raw_area) as u32;
    scaled.max(min_bitrate.min(base_bitrate)).min(base_bitrate)
}

pub fn tier_profile_for(cfg_quality: u8, force_eco: bool) -> TierProfile {
    if cfg_quality <= 30 {
        TierProfile {
            tier: StreamTier::UltraEco,
            max_fps: 15,
            max_in_flight: 1,
            h264_scale_pct: 47,
            h264_bitrate: 420_000,
            jpeg_scale_pct: 42,
            jpeg_idle_quality: 28,
            jpeg_motion_quality: 25,
            jpeg_slow_quality: 25,
            jpeg_sharp_quality: 38,
            slow_encode_threshold_ms: 24,
            allow_rtt_throttle: true,
        }
    } else if force_eco || cfg_quality <= 42 {
        TierProfile {
            tier: StreamTier::Eco,
            max_fps: 24,
            max_in_flight: 2,
            h264_scale_pct: 65,
            h264_bitrate: 950_000,
            jpeg_scale_pct: 52,
            jpeg_idle_quality: 36,
            jpeg_motion_quality: 30,
            jpeg_slow_quality: 26,
            jpeg_sharp_quality: 46,
            slow_encode_threshold_ms: 26,
            allow_rtt_throttle: true,
        }
    } else if cfg_quality <= 62 {
        TierProfile {
            tier: StreamTier::Norm,
            max_fps: 30,
            max_in_flight: 3,
            h264_scale_pct: 85,
            h264_bitrate: 2_400_000,
            jpeg_scale_pct: 70,
            jpeg_idle_quality: 54,
            jpeg_motion_quality: 46,
            jpeg_slow_quality: 38,
            jpeg_sharp_quality: 66,
            slow_encode_threshold_ms: 34,
            allow_rtt_throttle: false,
        }
    } else {
        TierProfile {
            tier: StreamTier::Hd,
            max_fps: 35,
            max_in_flight: 4,
            h264_scale_pct: 100,
            h264_bitrate: 3_600_000,
            jpeg_scale_pct: 82,
            jpeg_idle_quality: 76,
            jpeg_motion_quality: 66,
            jpeg_slow_quality: 56,
            jpeg_sharp_quality: 84,
            slow_encode_threshold_ms: 42,
            allow_rtt_throttle: false,
        }
    }
}

fn find_dirty_rect_in_band(
    prev: &[u8],
    curr: &[u8],
    w: u32,
    y_start: u32,
    y_end: u32,
) -> Option<(u32, u32, u32, u32)> {
    const TILE: u32 = 16;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    let mut ty = y_start;
    while ty < y_end {
        let ty_end = (ty + TILE).min(y_end);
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
                    x += 4;
                }
                y += 4;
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
    let ry = (min_y & !1).max(y_start).min(y_end);
    let rx2 = ((max_x + 7) & !7).min(w);
    let ry2 = ((max_y + 1) & !1).max(ry).min(y_end);
    let rw = rx2.saturating_sub(rx);
    let rh = ry2.saturating_sub(ry);
    if rw == 0 || rh == 0 {
        return None;
    }
    Some((rx, ry, rw, rh))
}

fn find_dirty_bands_scaled(
    prev: &[u8],
    curr: &[u8],
    w: u32,
    h: u32,
) -> Vec<(u32, u32, u32, u32)> {
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if prev.len() != curr.len() || curr.len() < expected || w == 0 || h == 0 {
        return vec![(0, 0, w, h)];
    }

    const BANDS: u32 = 4;
    let band_h = ((h / BANDS) & !1).max(16);
    let mut rects = Vec::with_capacity(BANDS as usize);
    for b in 0..BANDS {
        let y0 = b * band_h;
        if y0 >= h {
            break;
        }
        let y1 = if b == BANDS - 1 {
            h
        } else {
            ((b + 1) * band_h).min(h)
        };
        if let Some(r) = find_dirty_rect_in_band(prev, curr, w, y0, y1) {
            rects.push(r);
        }
    }
    rects
}

fn map_scaled_rect_to_desktop(
    rect: (u32, u32, u32, u32),
    dst_w: u32,
    dst_h: u32,
    src_w: u32,
    src_h: u32,
) -> (u16, u16, u16, u16) {
    let (srx, sry, srw, srh) = rect;
    let x1 = ((srx as u64 * src_w as u64) / dst_w.max(1) as u64).min(src_w as u64 - 1);
    let y1 = ((sry as u64 * src_h as u64) / dst_h.max(1) as u64).min(src_h as u64 - 1);
    let x2 = ((((srx + srw) as u64 * src_w as u64) + dst_w as u64 - 1) / dst_w.max(1) as u64)
        .min(src_w as u64);
    let y2 = ((((sry + srh) as u64 * src_h as u64) + dst_h as u64 - 1) / dst_h.max(1) as u64)
        .min(src_h as u64);
    let rw = x2.saturating_sub(x1).max(1).min(src_w as u64 - x1);
    let rh = y2.saturating_sub(y1).max(1).min(src_h as u64 - y1);
    (x1 as u16, y1 as u16, rw as u16, rh as u16)
}

struct ParallelPatchEncoder {
    tx: std::sync::mpsc::SyncSender<EncodeTask>,
    rx: std::sync::mpsc::Receiver<Vec<((u32, u32, u32, u32), Vec<u8>)>>,
}

struct EncodeTask {
    bgra_ptr: usize,
    bgra_len: usize,
    dst_w: u32,
    rects: Vec<(u32, u32, u32, u32)>,
    quality: u8,
}

impl ParallelPatchEncoder {
    fn new() -> Self {
        let (task_tx, task_rx) = std::sync::mpsc::sync_channel::<EncodeTask>(1);
        let (res_tx, res_rx) =
            std::sync::mpsc::sync_channel::<Vec<((u32, u32, u32, u32), Vec<u8>)>>(1);

        std::thread::Builder::new()
            .name("jpeg-worker-2".into())
            .spawn(move || {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let mut sub = Vec::new();
                while let Ok(task) = task_rx.recv() {
                    // Safety: sender borrows `curr_scaled` for the duration of `encode_batch`
                    // and blocks waiting on `res_rx.recv()` before mutating `curr_scaled`.
                    let bgra = unsafe {
                        std::slice::from_raw_parts(task.bgra_ptr as *const u8, task.bgra_len)
                    };
                    let mut out = Vec::with_capacity(task.rects.len());
                    for r in task.rects {
                        let mut jpg = Vec::new();
                        if encode_bgra_subrect_jpeg(
                            bgra,
                            task.dst_w,
                            r.0,
                            r.1,
                            r.2,
                            r.3,
                            task.quality,
                            &mut sub,
                            &mut jpg,
                        ) {
                            out.push((r, jpg));
                        }
                    }
                    if res_tx.send(out).is_err() {
                        break;
                    }
                }
            })
            .expect("Failed to spawn jpeg-worker-2 thread");

        Self {
            tx: task_tx,
            rx: res_rx,
        }
    }

    fn encode_batch(
        &self,
        bgra: &[u8],
        dst_w: u32,
        rects: &[(u32, u32, u32, u32)],
        quality: u8,
        local_sub: &mut Vec<u8>,
    ) -> Vec<((u32, u32, u32, u32), Vec<u8>)> {
        if rects.len() <= 1 {
            let mut out = Vec::with_capacity(rects.len());
            for &r in rects {
                let mut jpg = Vec::new();
                if encode_bgra_subrect_jpeg(
                    bgra,
                    dst_w,
                    r.0,
                    r.1,
                    r.2,
                    r.3,
                    quality,
                    local_sub,
                    &mut jpg,
                ) {
                    out.push((r, jpg));
                }
            }
            return out;
        }

        let mid = rects.len() / 2;
        let (left, right) = rects.split_at(mid);
        let sent_to_worker = self
            .tx
            .send(EncodeTask {
                bgra_ptr: bgra.as_ptr() as usize,
                bgra_len: bgra.len(),
                dst_w,
                rects: right.to_vec(),
                quality,
            })
            .is_ok();

        let mut left_out = Vec::with_capacity(rects.len());
        let first_slice = if sent_to_worker { left } else { rects };
        for &r in first_slice {
            let mut jpg = Vec::new();
            if encode_bgra_subrect_jpeg(
                bgra,
                dst_w,
                r.0,
                r.1,
                r.2,
                r.3,
                quality,
                local_sub,
                &mut jpg,
            ) {
                left_out.push((r, jpg));
            }
        }

        if sent_to_worker {
            if let Ok(right_out) = self.rx.recv() {
                left_out.extend(right_out);
            }
        }
        left_out
    }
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

enum GpuEncodeMsg {
    Frame {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        nv12_tex: ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
        bitrate: u32,
        force_idr: bool,
        rtc_on: bool,
        capture_ts_90k: u64,
    },
    CachedKeyframe {
        rtc_on: bool,
        src_w: u32,
        src_h: u32,
    },
    Reset,
}

type GpuMailbox = Arc<(Mutex<Option<GpuEncodeMsg>>, Condvar)>;

fn gpu_mailbox_has_frame(mailbox: &GpuMailbox) -> bool {
    let (lock, _) = &**mailbox;
    lock.lock()
        .map(|slot| matches!(*slot, Some(GpuEncodeMsg::Frame { .. })))
        .unwrap_or(false)
}

fn push_gpu_msg(mailbox: &GpuMailbox, msg: GpuEncodeMsg) {
    let (lock, cvar) = &**mailbox;
    if let Ok(mut slot) = lock.lock() {
        match (&*slot, msg) {
            (
                Some(GpuEncodeMsg::Frame {
                    force_idr: prev_idr,
                    ..
                }),
                GpuEncodeMsg::Frame {
                    device,
                    context,
                    nv12_tex,
                    src_w,
                    src_h,
                    dst_w,
                    dst_h,
                    fps,
                    bitrate,
                    force_idr,
                    rtc_on,
                    capture_ts_90k,
                },
            ) => {
                *slot = Some(GpuEncodeMsg::Frame {
                    device,
                    context,
                    nv12_tex,
                    src_w,
                    src_h,
                    dst_w,
                    dst_h,
                    fps,
                    bitrate,
                    force_idr: *prev_idr || force_idr,
                    rtc_on,
                    capture_ts_90k,
                });
            }
            (
                Some(GpuEncodeMsg::CachedKeyframe { .. }),
                GpuEncodeMsg::Frame {
                    device,
                    context,
                    nv12_tex,
                    src_w,
                    src_h,
                    dst_w,
                    dst_h,
                    fps,
                    bitrate,
                    rtc_on,
                    capture_ts_90k,
                    ..
                },
            ) => {
                *slot = Some(GpuEncodeMsg::Frame {
                    device,
                    context,
                    nv12_tex,
                    src_w,
                    src_h,
                    dst_w,
                    dst_h,
                    fps,
                    bitrate,
                    force_idr: true,
                    rtc_on,
                    capture_ts_90k,
                });
            }
            (_, next @ GpuEncodeMsg::Frame { .. }) => *slot = Some(next),
            (_, next @ GpuEncodeMsg::Reset) => *slot = Some(next),
            (None, next @ GpuEncodeMsg::CachedKeyframe { .. }) => *slot = Some(next),
            (Some(_), GpuEncodeMsg::CachedKeyframe { .. }) => {}
        }
        cvar.notify_one();
    }
}

fn next_monotonic_ts(candidate: u64, last: &mut u64) -> u64 {
    let ts = if *last > 0 && candidate <= *last {
        *last + 90
    } else {
        candidate
    };
    *last = ts;
    ts
}

fn emit_h264_packet(
    bytes: Vec<u8>,
    is_idr: bool,
    rtc_on: bool,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    ts_90k: u64,
    controls: &StreamControls,
    frame_tx: &watch::Sender<Arc<Vec<u8>>>,
    rtc_video_tx: &broadcast::Sender<Arc<H264Sample>>,
) {
    if rtc_on {
        let _ = rtc_video_tx.send(Arc::new(H264Sample {
            data: bytes,
            is_idr,
            ts_90k,
            width: dst_w as u16,
            height: dst_h as u16,
            desktop_w: src_w as u16,
            desktop_h: src_h as u16,
        }));
    } else {
        let ts_ms = (ts_90k / 90) as u32;
        let packet = encode_h264_frame(
            is_idr,
            ts_ms,
            dst_w as u16,
            dst_h as u16,
            src_w as u16,
            src_h as u16,
            &bytes,
        );
        controls.frame_queued.store(true, Ordering::Release);
        let _ = frame_tx.send(Arc::new(packet));
    }
    if is_idr {
        controls.force_keyframe.store(false, Ordering::Relaxed);
    }
}

pub fn spawn_screen_worker(controls: StreamControls) -> ScreenWorkerChannels {
    let initial_frame = Arc::new(Vec::new());
    let (frame_tx, frame_rx) = watch::channel(initial_frame);
    let (cursor_tx, cursor_rx) = watch::channel(encode_cursor_sync(0, 0));
    let (cursor_shape_tx, cursor_shape_rx) = watch::channel(Arc::new(Vec::new()));
    let (rtc_video_tx, _) = broadcast::channel::<Arc<H264Sample>>(10);
    let stream_start = Instant::now();
    let gpu_mailbox: GpuMailbox = Arc::new((Mutex::new(None), Condvar::new()));
    let h264_retry_after_ms = Arc::new(AtomicU64::new(0));
    let gpu_has_cached_frame = Arc::new(AtomicBool::new(false));

    // Stage 2 thread: owns MfH264Encoder so DXGI ReleaseFrame() never waits on QSV encode/re-init.
    {
        let mailbox = gpu_mailbox.clone();
        let retry_after = h264_retry_after_ms.clone();
        let has_cached_enc = gpu_has_cached_frame.clone();
        let controls_enc = controls.clone();
        let frame_tx_enc = frame_tx.clone();
        let rtc_video_tx_enc = rtc_video_tx.clone();
        std::thread::Builder::new()
            .name("h264-gpu-encode".into())
            .spawn(move || {
                let mut h264_enc: Option<MfH264Encoder> = None;
                let mut follow_up_at: Option<Instant> = None;
                let mut last_bitrate_update = Instant::now() - Duration::from_secs(10);
                let mut last_dims: (u32, u32, u32, u32) = (0, 0, 0, 0);
                let mut last_rtc_on = false;
                let mut last_emitted_ts_90k: u64 = 0;

                loop {
                    let wait_dur = match follow_up_at {
                        Some(due) => due
                            .saturating_duration_since(Instant::now())
                            .max(Duration::from_millis(1)),
                        None => Duration::from_millis(250),
                    };
                    let msg_opt = {
                        let (lock, cvar) = &*mailbox;
                        let mut guard = match lock.lock() {
                            Ok(g) => g,
                            Err(_) => break,
                        };
                        if guard.is_none() {
                            guard = match cvar.wait_timeout(guard, wait_dur) {
                                Ok((g, _)) => g,
                                Err(_) => break,
                            };
                        }
                        guard.take()
                    };

                    let Some(msg) = msg_opt else {
                        if let Some(due) = follow_up_at {
                            if Instant::now() >= due {
                                follow_up_at = None;
                                if let Some(enc) = h264_enc.as_mut() {
                                    if enc.has_cached_nv12() {
                                        let (src_w, src_h, dst_w, dst_h) = last_dims;
                                        let now_ts =
                                            (stream_start.elapsed().as_micros() as u64 * 90) / 1000;
                                        let res = enc.encode_d3d11_cached(false);
                                        while let Some((p_bytes, p_idr)) = enc.pop_pending_output()
                                        {
                                            let ts = next_monotonic_ts(
                                                now_ts.saturating_sub(90),
                                                &mut last_emitted_ts_90k,
                                            );
                                            emit_h264_packet(
                                                p_bytes,
                                                p_idr,
                                                last_rtc_on,
                                                src_w,
                                                src_h,
                                                dst_w,
                                                dst_h,
                                                ts,
                                                &controls_enc,
                                                &frame_tx_enc,
                                                &rtc_video_tx_enc,
                                            );
                                        }
                                        match res {
                                            Ok((bytes, is_idr)) if !bytes.is_empty() => {
                                                let ts = next_monotonic_ts(
                                                    now_ts,
                                                    &mut last_emitted_ts_90k,
                                                );
                                                emit_h264_packet(
                                                    bytes,
                                                    is_idr,
                                                    last_rtc_on,
                                                    src_w,
                                                    src_h,
                                                    dst_w,
                                                    dst_h,
                                                    ts,
                                                    &controls_enc,
                                                    &frame_tx_enc,
                                                    &rtc_video_tx_enc,
                                                );
                                            }
                                            Ok(_) => {}
                                            Err(err) => {
                                                eprintln!(
                                                    "[H264] Zero-copy follow-up failed ({err}), cooldown 3s"
                                                );
                                                h264_enc = None;
                                                has_cached_enc.store(false, Ordering::Release);
                                                retry_after.store(
                                                    stream_start.elapsed().as_millis() as u64 + 3000,
                                                    Ordering::Release,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    };

                    match msg {
                        GpuEncodeMsg::Reset => {
                            h264_enc = None;
                            follow_up_at = None;
                            has_cached_enc.store(false, Ordering::Release);
                        }
                        GpuEncodeMsg::CachedKeyframe {
                            rtc_on,
                            src_w,
                            src_h,
                        } => {
                            if let Some(enc) = h264_enc.as_mut() {
                                if enc.has_cached_nv12() {
                                    let (dst_w, dst_h) = enc.dims();
                                    let sw = src_w.max(dst_w);
                                    let sh = src_h.max(dst_h);
                                    last_dims = (sw, sh, dst_w, dst_h);
                                    last_rtc_on = rtc_on;
                                    let now_ts =
                                        (stream_start.elapsed().as_micros() as u64 * 90) / 1000;
                                    let res = enc.encode_d3d11_cached(true);
                                    while let Some((p_bytes, p_idr)) = enc.pop_pending_output() {
                                        let ts = next_monotonic_ts(
                                            now_ts.saturating_sub(90),
                                            &mut last_emitted_ts_90k,
                                        );
                                        emit_h264_packet(
                                            p_bytes,
                                            p_idr,
                                            rtc_on,
                                            sw,
                                            sh,
                                            dst_w,
                                            dst_h,
                                            ts,
                                            &controls_enc,
                                            &frame_tx_enc,
                                            &rtc_video_tx_enc,
                                        );
                                    }
                                    match res {
                                        Ok((bytes, is_idr)) if !bytes.is_empty() => {
                                            let ts = next_monotonic_ts(
                                                now_ts,
                                                &mut last_emitted_ts_90k,
                                            );
                                            emit_h264_packet(
                                                bytes,
                                                is_idr,
                                                rtc_on,
                                                sw,
                                                sh,
                                                dst_w,
                                                dst_h,
                                                ts,
                                                &controls_enc,
                                                &frame_tx_enc,
                                                &rtc_video_tx_enc,
                                            );
                                            if enc.is_async() && !is_idr {
                                                follow_up_at = Some(
                                                    Instant::now() + Duration::from_millis(25),
                                                );
                                            }
                                        }
                                        Ok(_) => {
                                            if enc.is_async() {
                                                follow_up_at = Some(
                                                    Instant::now() + Duration::from_millis(25),
                                                );
                                            }
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "[H264] Zero-copy cached KF failed ({err}), cooldown 3s"
                                            );
                                            h264_enc = None;
                                            follow_up_at = None;
                                            has_cached_enc.store(false, Ordering::Release);
                                            retry_after.store(
                                                stream_start.elapsed().as_millis() as u64 + 3000,
                                                Ordering::Release,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        GpuEncodeMsg::Frame {
                            device,
                            context,
                            nv12_tex,
                            src_w,
                            src_h,
                            dst_w,
                            dst_h,
                            fps,
                            bitrate,
                            force_idr,
                            rtc_on,
                            capture_ts_90k,
                        } => {
                            follow_up_at = None;
                            // Never re-init on FPS pacing changes or bitrate fluctuations!
                            let need_reinit = match h264_enc.as_ref() {
                                None => true,
                                Some(e) => !e.is_zero_copy || e.dims() != (dst_w, dst_h),
                            };
                            let mut freshly_created = false;
                            if need_reinit {
                                match MfH264Encoder::new_with_d3d11(
                                    dst_w,
                                    dst_h,
                                    fps,
                                    bitrate,
                                    Some((&device, &context)),
                                ) {
                                    Ok(enc) => {
                                        println!(
                                            "[H264] {} ready: {}x{} @ {}kbps (hw={}, zc={}, profile={})",
                                            enc.name,
                                            dst_w,
                                            dst_h,
                                            bitrate / 1000,
                                            enc.is_hardware,
                                            enc.is_zero_copy,
                                            enc.profile_name
                                        );
                                        h264_enc = Some(enc);
                                        freshly_created = true;
                                        last_bitrate_update = Instant::now();
                                    }
                                    Err(err) => {
                                        eprintln!(
                                            "[H264] Zero-copy init failed ({err}), cooldown 3s"
                                        );
                                        h264_enc = None;
                                        follow_up_at = None;
                                        has_cached_enc.store(false, Ordering::Release);
                                        retry_after.store(
                                            stream_start.elapsed().as_millis() as u64 + 3000,
                                            Ordering::Release,
                                        );
                                        continue;
                                    }
                                }
                            } else if let Some(e) = h264_enc.as_mut() {
                                if e.bitrate().abs_diff(bitrate) > 350_000
                                    && last_bitrate_update.elapsed() >= Duration::from_secs(2)
                                {
                                    let _ = e.set_bitrate_live(bitrate);
                                    last_bitrate_update = Instant::now();
                                }
                            }

                            last_dims = (src_w, src_h, dst_w, dst_h);
                            last_rtc_on = rtc_on;
                            if let Some(enc) = h264_enc.as_mut() {
                                let want_idr = force_idr || freshly_created;
                                let enc_t0 = Instant::now();
                                let mut enc_res = enc.encode_d3d11_nv12(&nv12_tex, want_idr);
                                controls_enc.last_encode_us.store(
                                    enc_t0.elapsed().as_micros().min(65535) as u32,
                                    Ordering::Relaxed,
                                );
                                controls_enc.encode_seq.fetch_add(1, Ordering::Release);
                                while let Some((p_bytes, p_idr)) = enc.pop_pending_output() {
                                    let ts = next_monotonic_ts(
                                        capture_ts_90k.saturating_sub(90),
                                        &mut last_emitted_ts_90k,
                                    );
                                    emit_h264_packet(
                                        p_bytes,
                                        p_idr,
                                        rtc_on,
                                        src_w,
                                        src_h,
                                        dst_w,
                                        dst_h,
                                        ts,
                                        &controls_enc,
                                        &frame_tx_enc,
                                        &rtc_video_tx_enc,
                                    );
                                }
                                if let Ok((ref b, _)) = enc_res {
                                    if b.is_empty() {
                                        if want_idr {
                                            for _ in 0..2 {
                                                enc_res = enc.encode_d3d11_cached(false);
                                                while let Some((p_bytes, p_idr)) =
                                                    enc.pop_pending_output()
                                                {
                                                    let ts = next_monotonic_ts(
                                                        capture_ts_90k.saturating_sub(90),
                                                        &mut last_emitted_ts_90k,
                                                    );
                                                    emit_h264_packet(
                                                        p_bytes,
                                                        p_idr,
                                                        rtc_on,
                                                        src_w,
                                                        src_h,
                                                        dst_w,
                                                        dst_h,
                                                        ts,
                                                        &controls_enc,
                                                        &frame_tx_enc,
                                                        &rtc_video_tx_enc,
                                                    );
                                                }
                                                if let Ok((ref b2, _)) = enc_res {
                                                    if !b2.is_empty() {
                                                        break;
                                                    }
                                                } else {
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                                match enc_res {
                                    Ok((bytes, is_idr)) if !bytes.is_empty() => {
                                        has_cached_enc
                                            .store(enc.has_cached_nv12(), Ordering::Release);
                                        let ts = next_monotonic_ts(
                                            capture_ts_90k,
                                            &mut last_emitted_ts_90k,
                                        );
                                        emit_h264_packet(
                                            bytes,
                                            is_idr,
                                            rtc_on,
                                            src_w,
                                            src_h,
                                            dst_w,
                                            dst_h,
                                            ts,
                                            &controls_enc,
                                            &frame_tx_enc,
                                            &rtc_video_tx_enc,
                                        );
                                        if should_schedule_async_flush(enc.is_async(), true) {
                                            follow_up_at =
                                                Some(Instant::now() + Duration::from_millis(25));
                                        }
                                    }
                                    Ok(_) => {
                                        has_cached_enc
                                            .store(enc.has_cached_nv12(), Ordering::Release);
                                        if should_schedule_async_flush(enc.is_async(), true) {
                                            follow_up_at =
                                                Some(Instant::now() + Duration::from_millis(25));
                                        }
                                    }
                                    Err(err) => {
                                        eprintln!(
                                            "[H264] Zero-copy encode failed ({err}), cooldown 3s"
                                        );
                                        h264_enc = None;
                                        follow_up_at = None;
                                        has_cached_enc.store(false, Ordering::Release);
                                        retry_after.store(
                                            stream_start.elapsed().as_millis() as u64 + 3000,
                                            Ordering::Release,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .expect("Failed to spawn h264-gpu-encode thread");
    }

    let rtc_video_tx_thread = rtc_video_tx.clone();
    let gpu_mailbox_cap = gpu_mailbox;
    let h264_retry_cap = h264_retry_after_ms;
    let gpu_has_cached_cap = gpu_has_cached_frame;

    // Stage 1 thread: DXGI capture + GPU VideoProcessorBlt (<0.5ms) + immediate ReleaseFrame().
    std::thread::Builder::new()
        .name("dxgi-capture".into())
        .spawn(move || {
            let mut dxgi = DxgiCapturer::new().ok();
            let mut gpu_conv: Option<GpuNv12Converter> = None;
            let mut curr_scaled = Vec::new();
            let mut prev_scaled = Vec::new();
            let mut prev_scaled_dims: (u32, u32) = (0, 0);
            let mut prev_desktop_dims: (u32, u32) = (0, 0);
            let mut x_lut: Vec<usize> = Vec::new();
            let mut lut_dims: (u32, u32) = (0, 0);
            let mut row_scratch = Vec::new();
            let mut sub_scratch = Vec::new();
            let mut gdi_scratch = Vec::new();
            let mut jpeg_scratch = Vec::new();
            let mut patch_encoder: Option<ParallelPatchEncoder> = None;
            let mut h264_enc: Option<MfH264Encoder> = None;
            let mut idle_since: Option<Instant> = None;
            let mut last_cursor = (u16::MAX, u16::MAX);
            let mut last_change_at = Instant::now();
            let mut sharp_sent = false;
            let mut last_sent_was_full_lowres = false;
            let mut last_client_state = false;
            let mut was_paused = false;
            let mut motion_streak: u32 = 0;
            let mut prev_area_pct: u64 = 0;
            let mut fast_video_ticks: u32 = 0;
            let mut last_power_state = (false, false);
            let mut last_power_refresh = Instant::now();
            let mut last_dxgi_retry = Instant::now();
            let mut last_cursor_tx = Instant::now() - Duration::from_secs(1);
            let mut motion_hold_until: Option<Instant> = None;
            let mut slow_encode_until: Option<Instant> = None;
            let mut next_frame_at: Option<Instant> = None;
            let mut encode_ewma_ms: f32 = 16.0;
            let mut last_seen_encode_seq: u32 = controls.encode_seq.load(Ordering::Acquire);
            let mut last_cached_kf_at = Instant::now() - Duration::from_secs(1);
            let mut mailbox_overwrites: u8 = 0;
            let mut timer_active = false;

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
                    if timer_active {
                        unsafe {
                            let _ = timeEndPeriod(1);
                        }
                        timer_active = false;
                    }
                    let idle_at = idle_since.get_or_insert_with(Instant::now);
                    let idle_dur = idle_at.elapsed();
                    if idle_dur >= Duration::from_secs(15) {
                        if gpu_conv.is_some()
                            || h264_enc.is_some()
                            || !curr_scaled.is_empty()
                            || !prev_scaled.is_empty()
                        {
                            gpu_conv = None;
                            h264_enc = None;
                            push_gpu_msg(&gpu_mailbox_cap, GpuEncodeMsg::Reset);
                            curr_scaled.clear();
                            curr_scaled.shrink_to_fit();
                            prev_scaled.clear();
                            prev_scaled.shrink_to_fit();
                            gdi_scratch.clear();
                            gdi_scratch.shrink_to_fit();
                            jpeg_scratch.clear();
                            jpeg_scratch.shrink_to_fit();
                            sub_scratch.clear();
                            sub_scratch.shrink_to_fit();
                            prev_scaled_dims = (0, 0);
                        }
                    }
                    if idle_dur >= Duration::from_secs(30) && dxgi.is_some() {
                        dxgi = None;
                    }
                    last_client_state = false;
                    motion_streak = 0;
                    prev_area_pct = 0;
                    fast_video_ticks = 0;
                    motion_hold_until = None;
                    slow_encode_until = None;
                    next_frame_at = None;
                    encode_ewma_ms = 16.0;
                    mailbox_overwrites = 0;
                    last_seen_encode_seq = controls.encode_seq.load(Ordering::Acquire);
                    std::thread::sleep(Duration::from_millis(80));
                    continue;
                }
                idle_since = None;
                if dxgi.is_none() && !last_client_state {
                    dxgi = DxgiCapturer::new().ok();
                }
                if !timer_active {
                    unsafe {
                        let _ = timeBeginPeriod(1);
                    }
                    timer_active = true;
                }

                let just_connected = !last_client_state;
                last_client_state = true;
                if just_connected {
                    h264_retry_cap.store(0, Ordering::Release);
                    mailbox_overwrites = 0;
                    crate::input::nudge_display_wake();
                }

                let cur_pos = get_cursor_pos();
                if cur_pos != last_cursor && last_cursor_tx.elapsed() >= Duration::from_millis(16) {
                    last_cursor = cur_pos;
                    last_cursor_tx = Instant::now();
                    let _ = cursor_tx.send(encode_cursor_sync(cur_pos.0, cur_pos.1));
                }

                let allow_screen = controls.allow_screen.load(Ordering::Relaxed);
                let raw_max_fps = controls.max_fps.load(Ordering::Relaxed).min(60);
                if !allow_screen || raw_max_fps == 0 {
                    if timer_active {
                        unsafe {
                            let _ = timeEndPeriod(1);
                        }
                        timer_active = false;
                    }
                    was_paused = true;
                    motion_streak = 0;
                    prev_area_pct = 0;
                    fast_video_ticks = 0;
                    motion_hold_until = None;
                    slow_encode_until = None;
                    next_frame_at = None;
                    encode_ewma_ms = 16.0;
                    mailbox_overwrites = 0;
                    last_seen_encode_seq = controls.encode_seq.load(Ordering::Acquire);
                    std::thread::sleep(Duration::from_millis(60));
                    continue;
                }
                if !timer_active {
                    unsafe {
                        let _ = timeBeginPeriod(1);
                    }
                    timer_active = true;
                }

                let force_eco = controls.force_eco.load(Ordering::Relaxed);
                let cfg_quality = controls.quality.load(Ordering::Relaxed).clamp(25, 95);
                let profile = tier_profile_for(cfg_quality, force_eco);
                let is_wan = controls.is_wan_client.load(Ordering::Relaxed);
                let rtt = controls.rtt_ms.load(Ordering::Relaxed);
                let max_in_flight: u8 = match profile.tier {
                    StreamTier::UltraEco => profile.max_in_flight,
                    StreamTier::Eco => {
                        if rtt > 220 {
                            1
                        } else {
                            profile.max_in_flight
                        }
                    }
                    StreamTier::Norm => {
                        if rtt > 240 {
                            2
                        } else {
                            profile.max_in_flight
                        }
                    }
                    StreamTier::Hd => profile.max_in_flight,
                };

                let rtc_on = controls.rtc_active.load(Ordering::Relaxed);
                // Sliding-window pacing for WebSocket only; WebRTC UDP has no ACK lock-step!
                if !rtc_on
                    && (controls.frame_queued.load(Ordering::Acquire)
                        || controls.in_flight_frames.load(Ordering::Acquire) >= max_in_flight)
                {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }

                let mut eff_max_fps = raw_max_fps.min(profile.max_fps);
                match profile.tier {
                    StreamTier::Eco if rtt > 200 => eff_max_fps = eff_max_fps.min(18),
                    StreamTier::Norm if rtt > 260 => eff_max_fps = eff_max_fps.min(24),
                    _ => {}
                }
                let now_stream_ms = stream_start.elapsed().as_millis() as u64;
                let h264_failed =
                    is_h264_in_cooldown(h264_retry_cap.load(Ordering::Acquire), now_stream_ms);
                let want_h264 = (rtc_on || controls.use_h264.load(Ordering::Relaxed)) && !h264_failed;
                if want_h264 {
                    let enc_seq = controls.encode_seq.load(Ordering::Acquire);
                    if enc_seq != last_seen_encode_seq {
                        last_seen_encode_seq = enc_seq;
                        let last_enc_us = controls.last_encode_us.load(Ordering::Relaxed);
                        if last_enc_us > 0 {
                            encode_ewma_ms = fold_encode_ewma(encode_ewma_ms, last_enc_us);
                        }
                    }
                    eff_max_fps = eff_max_fps.min(compute_adaptive_fps_cap(encode_ewma_ms));
                }
                let frame_budget = Duration::from_millis((1000 / eff_max_fps.max(1) as u64).max(15));
                let loop_start = Instant::now();
                let now_loop = Instant::now();
                let in_motion = motion_streak >= 2
                    || motion_hold_until.map(|t| now_loop < t).unwrap_or(false);
                let slow_encode = slow_encode_until.map(|t| now_loop < t).unwrap_or(false);
                let (scale_pct, eff_quality, allow_sharp_now) = if want_h264 {
                    let s = if profile.allow_rtt_throttle && rtt > 220 {
                        55u8
                    } else {
                        profile.h264_scale_pct
                    };
                    (s, cfg_quality, false)
                } else {
                    let s = profile.jpeg_scale_pct;
                    let mut q = profile.jpeg_idle_quality;
                    if in_motion {
                        q = profile.jpeg_motion_quality;
                    }
                    if slow_encode {
                        q = q.min(profile.jpeg_slow_quality);
                    }
                    if profile.allow_rtt_throttle && rtt > 200 {
                        q = q.min(28);
                    }
                    (s, q, true)
                };

                let force_kf = controls.force_keyframe.load(Ordering::Relaxed);
                let need_keyframe = just_connected || was_paused || force_kf;
                if need_keyframe {
                    prev_area_pct = 0;
                    fast_video_ticks = 0;
                }
                was_paused = false;

                let mut frame_sent_this_tick = false;

                // Stage 1 zero-copy GPU path: DXGI VRAM -> D3D11VideoProcessorBlt -> Flush -> ReleaseFrame().
                // Encoding happens asynchronously on h264-gpu-encode via drop-oldest single-slot mailbox.
                let try_zero_copy = want_h264 && dxgi.is_some();
                if try_zero_copy && !need_keyframe {
                    if gpu_mailbox_has_frame(&gpu_mailbox_cap) {
                        if mailbox_overwrites >= 1 {
                            std::thread::sleep(Duration::from_millis(6));
                            continue;
                        }
                        mailbox_overwrites += 1;
                    } else {
                        mailbox_overwrites = 0;
                    }
                }
                let mut zc_used = false;
                if try_zero_copy {
                    let mut reset_dxgi = false;
                    let mut conv_failed = false;
                    let mut queued_frame: Option<GpuEncodeMsg> = None;
                    let bwe_now = if rtc_on {
                        controls.bwe_bitrate_bps.load(Ordering::Relaxed)
                    } else {
                        0
                    };
                    let min_br = match profile.tier {
                        StreamTier::UltraEco => 300_000,
                        StreamTier::Eco => 600_000,
                        StreamTier::Norm => 1_200_000,
                        StreamTier::Hd => 2_000_000,
                    };
                    let base_br = if profile.allow_rtt_throttle && rtt > 220 {
                        profile.h264_bitrate.min(700_000)
                    } else {
                        profile.h264_bitrate
                    };
                    let bwe_scale_pct = controls.bwe_scale_pct.load(Ordering::Relaxed).clamp(45, 100);
                    let target_bitrate =
                        compute_target_bitrate(base_br, min_br, bwe_now, bwe_scale_pct);
                    controls
                        .last_bitrate_kbps
                        .store((target_bitrate / 1000).min(65535) as u16, Ordering::Relaxed);

                    if let Some(cap) = dxgi.as_mut() {
                        let dxgi_wait_ms: u32 =
                            if !need_keyframe && last_change_at.elapsed() >= Duration::from_millis(150) {
                                16
                            } else {
                                8
                            };
                        match cap.capture_gpu_bgra_with(
                            dxgi_wait_ms,
                            need_keyframe,
                            &cursor_shape_tx,
                            |dev, ctx, tex, src_w, src_h| {
                            let capture_ts_90k =
                                (stream_start.elapsed().as_micros() as u64 * 90) / 1000;
                            let (dst_w, dst_h) = compute_scaled_dims(src_w, src_h, scale_pct);
                            if gpu_conv
                                .as_ref()
                                .map(|c| c.dst_dims() != (dst_w, dst_h))
                                .unwrap_or(true)
                            {
                                gpu_conv = Some(GpuNv12Converter::new(
                                    dev,
                                    ctx,
                                    src_w,
                                    src_h,
                                    dst_w,
                                    dst_h,
                                    eff_max_fps as u32,
                                )?);
                            }
                            let blt_t0 = Instant::now();
                            let conv = gpu_conv.as_mut().unwrap();
                            let nv12_tex = conv.convert(tex, src_w, src_h)?;
                            unsafe {
                                ctx.Flush();
                            }
                            controls.last_blt_us.store(
                                blt_t0.elapsed().as_micros().min(65535) as u32,
                                Ordering::Relaxed,
                            );
                            Ok::<GpuEncodeMsg, String>(GpuEncodeMsg::Frame {
                                device: dev.clone(),
                                context: ctx.clone(),
                                nv12_tex,
                                src_w,
                                src_h,
                                dst_w,
                                dst_h,
                                fps: eff_max_fps as u32,
                                bitrate: target_bitrate,
                                force_idr: need_keyframe,
                                rtc_on,
                                capture_ts_90k,
                            })
                        }) {
                            Ok(Some((Ok(msg), _dirty_pct, _dirty_bbox))) => {
                                if let GpuEncodeMsg::Frame { src_w, src_h, .. } = &msg {
                                    prev_desktop_dims = (*src_w, *src_h);
                                }
                                queued_frame = Some(msg);
                            }
                            Ok(Some((Err(err), _, _))) => {
                                eprintln!("[H264] GPU NV12 convert failed ({err}), falling back");
                                conv_failed = true;
                            }
                            Ok(None) => {
                                if need_keyframe {
                                    if gpu_has_cached_cap.load(Ordering::Acquire) {
                                        if last_cached_kf_at.elapsed() >= Duration::from_millis(150) {
                                            last_cached_kf_at = Instant::now();
                                            push_gpu_msg(
                                                &gpu_mailbox_cap,
                                                GpuEncodeMsg::CachedKeyframe {
                                                    rtc_on,
                                                    src_w: prev_desktop_dims.0,
                                                    src_h: prev_desktop_dims.1,
                                                },
                                            );
                                        }
                                        zc_used = true;
                                    }
                                    // If GPU encoder has no cached NV12 yet (e.g. fresh connect on static desktop),
                                    // leave zc_used = false so GDI static keyframe capture produces a real IDR!
                                } else {
                                    zc_used = true;
                                }
                            }
                            Err(code) => {
                                reset_dxgi = true;
                                if code == DXGI_ERROR_ACCESS_LOST.0 {
                                    was_paused = true;
                                }
                            }
                        }
                    }

                    if reset_dxgi {
                        gpu_conv = None;
                        push_gpu_msg(&gpu_mailbox_cap, GpuEncodeMsg::Reset);
                        dxgi = DxgiCapturer::new().ok();
                        if dxgi.is_none() {
                            last_dxgi_retry = Instant::now();
                        }
                    } else if conv_failed {
                        gpu_conv = None;
                        push_gpu_msg(&gpu_mailbox_cap, GpuEncodeMsg::Reset);
                        h264_retry_cap.store(
                            stream_start.elapsed().as_millis() as u64 + 3000,
                            Ordering::Release,
                        );
                    } else if let Some(msg) = queued_frame {
                        h264_enc = None;
                        push_gpu_msg(&gpu_mailbox_cap, msg);
                        zc_used = true;
                        frame_sent_this_tick = true;
                        last_change_at = Instant::now();
                    }
                }

                let mut captured_quad: Option<(u32, u32, u32, u32)> = None;
                let mut got_new_pixels = false;

                if !zc_used {
                if let Some(cap) = dxgi.as_mut() {
                    match cap.capture_scaled_bgra(
                        16,
                        scale_pct,
                        need_keyframe,
                        &prev_scaled,
                        prev_scaled_dims,
                        &mut curr_scaled,
                        &mut row_scratch,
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
                                if dxgi.is_some() {
                                    was_paused = true;
                                } else {
                                    last_dxgi_retry = Instant::now();
                                }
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
                    if dxgi.is_none() && last_dxgi_retry.elapsed() >= Duration::from_millis(400) {
                        last_dxgi_retry = Instant::now();
                        dxgi = DxgiCapturer::new().ok();
                        if dxgi.is_some() {
                            was_paused = true;
                        }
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
                }

                if got_new_pixels {
                    if let Some((src_w, src_h, dst_w, dst_h)) = captured_quad {
                        prev_desktop_dims = (src_w, src_h);

                        if want_h264 {
                            let target_bitrate: u32 = if profile.allow_rtt_throttle && rtt > 220 {
                                700_000
                            } else {
                                profile.h264_bitrate
                            };

                            let need_reinit = match h264_enc.as_ref() {
                                None => true,
                                Some(e) => {
                                    e.dims() != (dst_w, dst_h)
                                        || e.bitrate().abs_diff(target_bitrate) > 350_000
                                        || e.fps().abs_diff(eff_max_fps as u32) >= 6
                                }
                            };
                            let mut freshly_created = false;
                            if need_reinit {
                                match MfH264Encoder::new(dst_w, dst_h, eff_max_fps as u32, target_bitrate) {
                                    Ok(enc) => {
                                        println!(
                                            "[H264] {} ready: {}x{} @ {}kbps (hw={})",
                                            enc.name,
                                            dst_w,
                                            dst_h,
                                            target_bitrate / 1000,
                                            enc.is_hardware
                                        );
                                        h264_enc = Some(enc);
                                        freshly_created = true;
                                    }
                                    Err(err) => {
                                        eprintln!("[H264] Init failed ({err}), cooldown 3s");
                                        h264_enc = None;
                                        h264_retry_cap.store(
                                            stream_start.elapsed().as_millis() as u64 + 3000,
                                            Ordering::Release,
                                        );
                                    }
                                }
                            }

                            if let Some(enc) = h264_enc.as_mut() {
                                let force_idr = need_keyframe || freshly_created;
                                let mut enc_res = enc.encode_bgra(&curr_scaled, force_idr);
                                if let Ok((ref b, _)) = enc_res {
                                    if b.is_empty() {
                                        // Flush async MFT pipeline using cached NV12 (no redundant CPU BGRA->NV12)
                                        for _ in 0..2 {
                                            enc_res = enc.encode_cached_nv12(false);
                                            if let Ok((ref b2, _)) = enc_res {
                                                if !b2.is_empty() {
                                                    break;
                                                }
                                            } else {
                                                break;
                                            }
                                        }
                                    }
                                }
                                match enc_res {
                                    Ok((bytes, is_idr)) if !bytes.is_empty() => {
                                        if rtc_on {
                                            let ts_90k =
                                                (stream_start.elapsed().as_micros() as u64 * 90) / 1000;
                                            let _ = rtc_video_tx_thread.send(Arc::new(H264Sample {
                                                data: bytes,
                                                is_idr,
                                                ts_90k,
                                                width: dst_w as u16,
                                                height: dst_h as u16,
                                                desktop_w: src_w as u16,
                                                desktop_h: src_h as u16,
                                            }));
                                        } else {
                                            let ts_ms = stream_start.elapsed().as_millis() as u32;
                                            let packet = encode_h264_frame(
                                                is_idr,
                                                ts_ms,
                                                dst_w as u16,
                                                dst_h as u16,
                                                src_w as u16,
                                                src_h as u16,
                                                &bytes,
                                            );
                                            controls.frame_queued.store(true, Ordering::Release);
                                            let _ = frame_tx.send(Arc::new(packet));
                                        }
                                        frame_sent_this_tick = true;
                                        if is_idr {
                                            controls.force_keyframe.store(false, Ordering::Relaxed);
                                        }
                                        std::mem::swap(&mut prev_scaled, &mut curr_scaled);
                                        prev_scaled_dims = (dst_w, dst_h);
                                        last_change_at = Instant::now();
                                    }
                                    Ok(_) => {}
                                    Err(err) => {
                                        eprintln!("[H264] Encode failed ({err}), cooldown 3s");
                                        h264_enc = None;
                                        h264_retry_cap.store(
                                            stream_start.elapsed().as_millis() as u64 + 3000,
                                            Ordering::Release,
                                        );
                                    }
                                }
                            }
                        }

                        if !frame_sent_this_tick
                            && (!want_h264
                                || is_h264_in_cooldown(
                                    h264_retry_cap.load(Ordering::Acquire),
                                    stream_start.elapsed().as_millis() as u64,
                                ))
                        {
                        let enc_t0 = Instant::now();
                        if need_keyframe
                            || prev_scaled_dims != (dst_w, dst_h)
                            || prev_scaled.len() != curr_scaled.len()
                        {
                            if dst_h >= 120 {
                                let mid_y = (dst_h / 2) & !1;
                                let split_rects = [(0, 0, dst_w, mid_y), (0, mid_y, dst_w, dst_h - mid_y)];
                                let encoded = patch_encoder.get_or_insert_with(ParallelPatchEncoder::new).encode_batch(
                                    &curr_scaled,
                                    dst_w,
                                    &split_rects,
                                    eff_quality,
                                    &mut sub_scratch,
                                );
                                if !encoded.is_empty() {
                                    let batch_refs: Vec<((u16, u16, u16, u16), &[u8])> = encoded
                                        .iter()
                                        .map(|(r, jpg)| {
                                            (
                                                map_scaled_rect_to_desktop(
                                                    *r, dst_w, dst_h, src_w, src_h,
                                                ),
                                                jpg.as_slice(),
                                            )
                                        })
                                        .collect();
                                    let packet = encode_screen_patch_batch(
                                        src_w as u16,
                                        src_h as u16,
                                        &batch_refs,
                                    );
                                    controls.frame_queued.store(true, Ordering::Release);
                                    let _ = frame_tx.send(Arc::new(packet));
                                    frame_sent_this_tick = true;
                                    controls.force_keyframe.store(false, Ordering::Relaxed);
                                }
                            } else if encode_bgra_full_jpeg(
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
                            let enc_ms = enc_t0.elapsed().as_millis() as u64;
                            if enc_ms > profile.slow_encode_threshold_ms {
                                slow_encode_until = Some(Instant::now() + Duration::from_secs(3));
                            }
                            std::mem::swap(&mut prev_scaled, &mut curr_scaled);
                            prev_scaled_dims = (dst_w, dst_h);
                            last_change_at = Instant::now();
                            sharp_sent = false;
                            last_sent_was_full_lowres = allow_sharp_now;
                        } else if motion_streak >= 3
                            && prev_area_pct >= 60
                            && dst_h >= 120
                            && fast_video_ticks < 6
                        {
                            fast_video_ticks = fast_video_ticks.saturating_add(1);
                            motion_streak = motion_streak.saturating_add(1);
                            motion_hold_until = Some(Instant::now() + Duration::from_secs(2));
                            last_change_at = Instant::now();
                            let mid_y = (dst_h / 2) & !1;
                            let split_rects = [(0, 0, dst_w, mid_y), (0, mid_y, dst_w, dst_h - mid_y)];
                            let encoded = patch_encoder.get_or_insert_with(ParallelPatchEncoder::new).encode_batch(
                                &curr_scaled,
                                dst_w,
                                &split_rects,
                                eff_quality,
                                &mut sub_scratch,
                            );
                            if !encoded.is_empty() {
                                let batch_refs: Vec<((u16, u16, u16, u16), &[u8])> = encoded
                                    .iter()
                                    .map(|(r, jpg)| {
                                        (
                                            map_scaled_rect_to_desktop(
                                                *r, dst_w, dst_h, src_w, src_h,
                                            ),
                                            jpg.as_slice(),
                                        )
                                    })
                                    .collect();
                                let packet = encode_screen_patch_batch(
                                    src_w as u16,
                                    src_h as u16,
                                    &batch_refs,
                                );
                                controls.frame_queued.store(true, Ordering::Release);
                                let _ = frame_tx.send(Arc::new(packet));
                                frame_sent_this_tick = true;
                            }
                            let enc_ms = enc_t0.elapsed().as_millis() as u64;
                            if enc_ms > profile.slow_encode_threshold_ms {
                                slow_encode_until = Some(Instant::now() + Duration::from_secs(3));
                            }
                            sharp_sent = false;
                            last_sent_was_full_lowres = allow_sharp_now;
                            std::mem::swap(&mut prev_scaled, &mut curr_scaled);
                        } else {
                            fast_video_ticks = 0;
                            let dirty_bands =
                                find_dirty_bands_scaled(&prev_scaled, &curr_scaled, dst_w, dst_h);
                            if dirty_bands.is_empty() {
                                motion_streak = 0;
                                prev_area_pct = 0;
                            } else {
                                motion_streak = motion_streak.saturating_add(1);
                                if motion_streak >= 2 {
                                    motion_hold_until = Some(Instant::now() + Duration::from_secs(2));
                                }
                                last_change_at = Instant::now();
                                let dirty_area: u64 = dirty_bands
                                    .iter()
                                    .map(|r| r.2 as u64 * r.3 as u64)
                                    .sum();
                                let area_pct = dirty_area * 100 / (dst_w as u64 * dst_h as u64).max(1);
                                prev_area_pct = area_pct;

                                if dirty_bands.len() == 1
                                    && area_pct < 65
                                    && (dirty_bands[0].3 < 180
                                        || (dirty_bands[0].2 as u64 * dirty_bands[0].3 as u64)
                                            < (dst_w as u64 * dst_h as u64) / 3)
                                {
                                    let (srx, sry, srw, srh) = dirty_bands[0];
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
                                        let (rx, ry, rw, rh) = map_scaled_rect_to_desktop(
                                            (srx, sry, srw, srh),
                                            dst_w,
                                            dst_h,
                                            src_w,
                                            src_h,
                                        );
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
                                    sharp_sent = false;
                                    last_sent_was_full_lowres = allow_sharp_now;
                                } else {
                                    let encode_rects = if area_pct >= 65 && dst_h >= 120 {
                                        let mid_y = (dst_h / 2) & !1;
                                        vec![(0, 0, dst_w, mid_y), (0, mid_y, dst_w, dst_h - mid_y)]
                                    } else if dirty_bands.len() == 1 && dirty_bands[0].3 >= 180 {
                                        // Split large single dirty rect horizontally so both Celeron N4000 cores encode in parallel
                                        let (rx, ry, rw, rh) = dirty_bands[0];
                                        let half = ((rh / 2) & !1).max(16);
                                        vec![(rx, ry, rw, half), (rx, ry + half, rw, rh - half)]
                                    } else if (is_wan || rtt > 45 || motion_streak >= 2)
                                        && dirty_bands.len() > 2
                                        && dst_h >= 120
                                    {
                                        // During active video playback, merge into at most 2 bands
                                        // to halve createImageBitmap IPC overhead on Redmi 13C.
                                        let min_x = dirty_bands.iter().map(|r| r.0).min().unwrap_or(0);
                                        let max_x = dirty_bands.iter().map(|r| r.0 + r.2).max().unwrap_or(dst_w);
                                        let min_y = dirty_bands.iter().map(|r| r.1).min().unwrap_or(0);
                                        let max_y = dirty_bands.iter().map(|r| r.1 + r.3).max().unwrap_or(dst_h);
                                        let rw = max_x.saturating_sub(min_x).max(16);
                                        let total_h = max_y.saturating_sub(min_y);
                                        if total_h >= 64 {
                                            let half = ((total_h / 2) & !1).max(16);
                                            vec![
                                                (min_x, min_y, rw, half),
                                                (min_x, min_y + half, rw, total_h - half),
                                            ]
                                        } else {
                                            dirty_bands
                                        }
                                    } else {
                                        dirty_bands
                                    };
                                    let encoded = patch_encoder.get_or_insert_with(ParallelPatchEncoder::new).encode_batch(
                                        &curr_scaled,
                                        dst_w,
                                        &encode_rects,
                                        eff_quality,
                                        &mut sub_scratch,
                                    );
                                    if !encoded.is_empty() {
                                        let batch_refs: Vec<((u16, u16, u16, u16), &[u8])> = encoded
                                            .iter()
                                            .map(|(r, jpg)| {
                                                (
                                                    map_scaled_rect_to_desktop(
                                                        *r, dst_w, dst_h, src_w, src_h,
                                                    ),
                                                    jpg.as_slice(),
                                                )
                                            })
                                            .collect();
                                        let packet = encode_screen_patch_batch(
                                            src_w as u16,
                                            src_h as u16,
                                            &batch_refs,
                                        );
                                        controls.frame_queued.store(true, Ordering::Release);
                                        let _ = frame_tx.send(Arc::new(packet));
                                        frame_sent_this_tick = true;
                                    }
                                    sharp_sent = false;
                                    last_sent_was_full_lowres = allow_sharp_now;
                                }
                                if frame_sent_this_tick {
                                    let enc_ms = enc_t0.elapsed().as_millis() as u64;
                                    if enc_ms > profile.slow_encode_threshold_ms {
                                        slow_encode_until = Some(Instant::now() + Duration::from_secs(3));
                                    }
                                }
                                std::mem::swap(&mut prev_scaled, &mut curr_scaled);
                            }
                        }
                        }
                    }
                } else if last_change_at.elapsed() >= Duration::from_millis(140) {
                    motion_streak = 0;
                    prev_area_pct = 0;
                    fast_video_ticks = 0;
                }

                let idle_sharp_wait = if is_wan || rtt > 45 {
                    Duration::from_millis(1100)
                } else {
                    Duration::from_millis(850)
                };
                if !frame_sent_this_tick
                    && !want_h264
                    && motion_streak == 0
                    && last_sent_was_full_lowres
                    && !sharp_sent
                    && !prev_scaled.is_empty()
                    && prev_desktop_dims != (0, 0)
                    && prev_scaled_dims != (0, 0)
                    && last_change_at.elapsed() >= idle_sharp_wait
                {
                    let sharp_q = profile.jpeg_sharp_quality;
                    sharp_sent = true;
                    last_sent_was_full_lowres = false;
                    let (sw, sh) = prev_scaled_dims;
                    let (dw, dh) = prev_desktop_dims;
                    if sh >= 120 {
                        let mid_y = (sh / 2) & !1;
                        let split_rects = [(0, 0, sw, mid_y), (0, mid_y, sw, sh - mid_y)];
                        let encoded = patch_encoder.get_or_insert_with(ParallelPatchEncoder::new).encode_batch(
                            &prev_scaled,
                            sw,
                            &split_rects,
                            sharp_q,
                            &mut sub_scratch,
                        );
                        if !encoded.is_empty() {
                            let batch_refs: Vec<((u16, u16, u16, u16), &[u8])> = encoded
                                .iter()
                                .map(|(r, jpg)| {
                                    (map_scaled_rect_to_desktop(*r, sw, sh, dw, dh), jpg.as_slice())
                                })
                                .collect();
                            let packet = encode_screen_patch_batch(dw as u16, dh as u16, &batch_refs);
                            controls.frame_queued.store(true, Ordering::Release);
                            let _ = frame_tx.send(Arc::new(packet));
                            frame_sent_this_tick = true;
                        }
                    } else if encode_bgra_full_jpeg(&prev_scaled, sw, sh, sharp_q, &mut jpeg_scratch) {
                        let packet = encode_screen_frame(dw as u16, dh as u16, &jpeg_scratch);
                        controls.frame_queued.store(true, Ordering::Release);
                        let _ = frame_tx.send(Arc::new(packet));
                        frame_sent_this_tick = true;
                    }
                }

                // Zero-copy H.264 uses microsecond deadline pacing without mouse/scroll burst bypass.
                // JPEG fallback keeps wake_capture responsiveness.
                if frame_sent_this_tick && zc_used {
                    let frame_interval = Duration::from_micros(1_000_000u64 / (eff_max_fps.max(1) as u64));
                    let now = Instant::now();
                    let target = match next_frame_at {
                        Some(prev) => {
                            let next = prev + frame_interval;
                            if next > now + frame_interval {
                                now + frame_interval
                            } else if next <= now {
                                now + frame_interval
                            } else {
                                next
                            }
                        }
                        None => now + frame_interval,
                    };
                    next_frame_at = Some(target);
                    while Instant::now() < target {
                        if controls.force_keyframe.load(Ordering::Relaxed) {
                            break;
                        }
                        let rem = target.saturating_duration_since(Instant::now());
                        std::thread::sleep(rem.min(Duration::from_millis(8)));
                    }
                } else if frame_sent_this_tick {
                    next_frame_at = None;
                    while loop_start.elapsed() < frame_budget {
                        if controls.wake_capture.swap(false, Ordering::Relaxed)
                            || controls.force_keyframe.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        let rem = frame_budget.saturating_sub(loop_start.elapsed());
                        std::thread::sleep(rem.min(Duration::from_millis(2)));
                    }
                } else {
                    next_frame_at = None;
                }
            }
        })
        .expect("Failed to spawn dxgi-capture thread");

    ScreenWorkerChannels {
        frame_rx,
        cursor_rx,
        cursor_shape_rx,
        rtc_video_tx,
    }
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

        let bands = find_dirty_bands_scaled(&prev, &curr, w, h);
        assert!(!bands.is_empty());
        let min_x = bands.iter().map(|r| r.0).min().unwrap();
        let min_y = bands.iter().map(|r| r.1).min().unwrap();
        let max_x = bands.iter().map(|r| r.0 + r.2).max().unwrap();
        let max_y = bands.iter().map(|r| r.1 + r.3).max().unwrap();
        assert!(min_x <= 80 && min_y <= 40);
        assert!(max_x >= 180 && max_y >= 140);

        let mut jpeg = Vec::new();
        assert!(encode_bgra_full_jpeg(&curr, w, h, 38, &mut jpeg));
        assert!(jpeg.len() > 200);
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);

        prev.copy_from_slice(&curr);
        assert!(find_dirty_bands_scaled(&prev, &curr, w, h).is_empty());

        // Top-left + bottom-right dirty bands should produce 2 separate compact rects
        for y in 10..40 {
            for x in 10..50 {
                let i = ((y * w + x) * 4) as usize;
                curr[i] = 250;
            }
        }
        for y in 300..340 {
            for x in 500..580 {
                let i = ((y * w + x) * 4) as usize;
                curr[i + 1] = 250;
            }
        }
        let multi = find_dirty_bands_scaled(&prev, &curr, w, h);
        assert_eq!(multi.len(), 2);
        let encoder = ParallelPatchEncoder::new();
        let mut local_sub = Vec::new();
        let encoded = encoder.encode_batch(&curr, w, &multi, 48, &mut local_sub);
        assert_eq!(encoded.len(), 2);
    }

    #[test]
    fn test_stream_tier_strict_boundaries() {
        let eco = tier_profile_for(36, false);
        let norm = tier_profile_for(54, false);
        let hd = tier_profile_for(78, false);

        assert_eq!(eco.tier, StreamTier::Eco);
        assert_eq!(norm.tier, StreamTier::Norm);
        assert_eq!(hd.tier, StreamTier::Hd);

        assert!(eco.max_fps < norm.max_fps && norm.max_fps < hd.max_fps);
        assert!(eco.max_in_flight < norm.max_in_flight && norm.max_in_flight < hd.max_in_flight);
        assert!(eco.h264_scale_pct < norm.h264_scale_pct && norm.h264_scale_pct < hd.h264_scale_pct);
        assert!(eco.h264_bitrate < norm.h264_bitrate && norm.h264_bitrate < hd.h264_bitrate);
        assert!(eco.jpeg_scale_pct < norm.jpeg_scale_pct && norm.jpeg_scale_pct < hd.jpeg_scale_pct);
        assert!(
            eco.jpeg_idle_quality < norm.jpeg_idle_quality
                && norm.jpeg_idle_quality < hd.jpeg_idle_quality
        );
        assert!(
            eco.jpeg_motion_quality < norm.jpeg_motion_quality
                && norm.jpeg_motion_quality < hd.jpeg_motion_quality
        );
        assert!(
            eco.jpeg_slow_quality < norm.jpeg_slow_quality
                && norm.jpeg_slow_quality < hd.jpeg_slow_quality
        );
        assert!(
            eco.jpeg_sharp_quality < norm.jpeg_sharp_quality
                && norm.jpeg_sharp_quality < hd.jpeg_sharp_quality
        );

        let forced = tier_profile_for(80, true);
        assert_eq!(forced.tier, StreamTier::Eco);

        assert_eq!(compute_scaled_dims(1366, 768, 100), (1366, 768));
    }

    #[test]
    fn test_apply_viewport_cap() {
        assert_eq!(apply_viewport_cap(1366, 768, 0, 0), (1366, 768));
        assert_eq!(apply_viewport_cap(1366, 768, 768, 0), (768, 432));
        assert_eq!(apply_viewport_cap(768, 432, 1024, 0), (768, 432));
    }

    #[test]
    fn test_scale_bitrate_and_ultra_eco_tier() {
        let ultra = tier_profile_for(28, false);
        let eco = tier_profile_for(36, false);
        let norm = tier_profile_for(54, false);
        let hd = tier_profile_for(78, false);
        assert_eq!(ultra.tier, StreamTier::UltraEco);
        assert!(ultra.max_fps < eco.max_fps);
        assert!(ultra.h264_bitrate < eco.h264_bitrate);
        assert!(eco.h264_bitrate < norm.h264_bitrate);
        assert!(norm.h264_bitrate < hd.h264_bitrate);

        let scaled = scale_bitrate_for_dims(4_500_000, 1366, 768, 768, 432, 1_400_000);
        assert!((1_400_000..=1_500_000).contains(&scaled), "unexpected scaled bitrate: {scaled}");
        assert_eq!(scale_bitrate_for_dims(4_500_000, 1366, 768, 1366, 768, 1_400_000), 4_500_000);
    }

    #[test]
    fn test_convert_monochrome_and_color_pointer_shape() {
        // 2x2 COLOR (BGRA -> RGBA)
        let color_raw = [
            10, 20, 30, 255, 40, 50, 60, 128, 70, 80, 90, 255, 0, 0, 0, 0,
        ];
        let (cw, ch, crgba) = convert_dxgi_pointer_to_rgba(
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            2,
            2,
            8,
            &color_raw,
        )
        .expect("color pointer");
        assert_eq!((cw, ch), (2, 2));
        assert_eq!(&crgba[0..4], &[30, 20, 10, 255]);
        assert_eq!(&crgba[4..8], &[60, 50, 40, 128]);
        assert_eq!(&crgba[12..16], &[0, 0, 0, 0]);

        // 8x4 MONOCHROME (real height = 2: top 2 bytes AND mask, bottom 2 bytes XOR mask)
        // Row 0: AND=0xFF, XOR=0x80 => pixel (0,0) inverted (white + halo on neighbors)
        // Row 1: AND=0xFF, XOR=0x00 => transparent unless haloed by (0,0)
        let mono_raw = [0xFFu8, 0xFF, 0x80, 0x00];
        let (mw, mh, mrgba) = convert_dxgi_pointer_to_rgba(
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            8,
            4,
            1,
            &mono_raw,
        )
        .expect("mono pointer");
        assert_eq!((mw, mh), (8, 2));
        assert_eq!(&mrgba[0..4], &[255, 255, 255, 255]); // inverted white
        assert_eq!(&mrgba[4..8], &[0, 0, 0, 230]); // halo right neighbor
        assert_eq!(&mrgba[8 * 4..8 * 4 + 4], &[0, 0, 0, 230]); // halo bottom neighbor
        assert_eq!(&mrgba[7 * 4..7 * 4 + 4], &[0, 0, 0, 0]); // far pixel stays transparent
    }

    #[test]
    fn test_adaptive_fps_cap_and_non_double_throttled_bitrate() {
        assert_eq!(compute_adaptive_fps_cap(0.0), 60);
        assert_eq!(compute_adaptive_fps_cap(1.5), 60);
        assert_eq!(compute_adaptive_fps_cap(15.0), 60);
        assert_eq!(compute_adaptive_fps_cap(30.0), 30);
        assert_eq!(compute_adaptive_fps_cap(41.5), 21);
        assert_eq!(compute_adaptive_fps_cap(100.0), 15);

        // No double multiplication: min(base * dg, bwe * 0.85) instead of (bwe * 0.85) * dg
        assert_eq!(compute_target_bitrate(4_500_000, 1_500_000, 0, 100), 4_500_000);
        assert_eq!(compute_target_bitrate(4_500_000, 1_500_000, 0, 80), 3_600_000);
        // When bwe_now * 0.85 (2.55M) < base * 0.80 (3.6M), pick 2.55M (not 2.04M!)
        assert_eq!(
            compute_target_bitrate(4_500_000, 1_500_000, 3_000_000, 80),
            2_550_000
        );
        // Never drop below min_br
        assert_eq!(
            compute_target_bitrate(4_500_000, 2_000_000, 1_000_000, 45),
            2_000_000
        );
    }

    #[test]
    fn test_async_flush_and_ewma_outlier_clamp() {
        assert!(should_schedule_async_flush(true, true));
        assert!(!should_schedule_async_flush(true, false));
        assert!(!should_schedule_async_flush(false, true));
        assert!(!should_schedule_async_flush(false, false));

        // A single 120ms spike must be clamped to 45ms so EWMA doesn't collapse to 15 FPS
        let spiked = fold_encode_ewma(16.0, 120_000);
        assert!((spiked - (16.0 * 0.70 + 45.0 * 0.30)).abs() < 0.01);
        assert!(compute_adaptive_fps_cap(spiked) >= 30);

        // Normal 12ms samples smoothly pull EWMA back down
        let mut ewma = spiked;
        for _ in 0..8 {
            ewma = fold_encode_ewma(ewma, 12_000);
        }
        assert!(ewma < 14.0, "expected EWMA to recover below 14ms, got {ewma}");
        assert_eq!(compute_adaptive_fps_cap(ewma), 60);
    }

    #[test]
    fn test_h264_cooldown_recovery() {
        assert!(!is_h264_in_cooldown(0, 0));
        assert!(!is_h264_in_cooldown(0, 50_000));
        assert!(is_h264_in_cooldown(5_000, 2_000));
        assert!(is_h264_in_cooldown(5_000, 4_999));
        assert!(!is_h264_in_cooldown(5_000, 5_000));
        assert!(!is_h264_in_cooldown(5_000, 8_000));
    }
}
