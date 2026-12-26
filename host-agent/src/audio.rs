use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;
use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{S_FALSE, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

use crate::protocol::encode_audio_adpcm_frame;

const TARGET_SAMPLE_RATE: u32 = 24_000;
const OPUS_SAMPLE_RATE: u32 = 48_000;
const OPUS_FRAME_SAMPLES: usize = 960; // 20 ms @ 48 kHz
const OPUS_CHANNELS: usize = 2;
const OPUS_STEREO_BITRATE_BPS: i32 = 64_000;
const OPUS_MONO_BITRATE_BPS: i32 = 32_000;
const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

// Undocumented Windows COM PolicyConfig used by EarTrumpet / SoundSwitch to change default playback device
const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

#[derive(Clone, Debug)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Clone)]
pub struct OpusPacket {
    pub data: Vec<u8>,
    pub ts_48k: u64,
    pub talkspurt: bool,
}

#[derive(Clone)]
pub struct AudioControls {
    pub enabled: Arc<AtomicBool>,
    pub rtc_audio_active: Arc<AtomicBool>,
    pub ws_audio_active: Arc<AtomicBool>,
    pub ultra_eco: Arc<AtomicBool>,
    pub mute_laptop: Arc<AtomicBool>,
    pub laptop_muted_by_us: Arc<AtomicBool>,
    pub reinit: Arc<AtomicBool>,
    pub packet_loss_pct: Arc<AtomicU8>,
}

impl AudioControls {
    pub fn new() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(false)),
            rtc_audio_active: Arc::new(AtomicBool::new(false)),
            ws_audio_active: Arc::new(AtomicBool::new(false)),
            ultra_eco: Arc::new(AtomicBool::new(false)),
            mute_laptop: Arc::new(AtomicBool::new(false)),
            laptop_muted_by_us: Arc::new(AtomicBool::new(false)),
            reinit: Arc::new(AtomicBool::new(false)),
            packet_loss_pct: Arc::new(AtomicU8::new(0)),
        }
    }
}

pub fn compute_opus_fec_params(loss_pct: u8, ultra_eco: bool) -> (bool, i32) {
    if ultra_eco || loss_pct >= 2 {
        (true, (loss_pct as i32).clamp(5, 20))
    } else {
        (false, 0)
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init_mta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct TimerPeriodGuard(u32);

impl TimerPeriodGuard {
    fn new(period_ms: u32) -> Self {
        unsafe {
            let _ = timeBeginPeriod(period_ms);
        }
        Self(period_ms)
    }
}

impl Drop for TimerPeriodGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = timeEndPeriod(self.0);
        }
    }
}

pub fn list_audio_outputs() -> Vec<AudioOutputDevice> {
    let _com = ComGuard::init_mta();
    let mut devices = Vec::new();
    unsafe {
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return devices;
        };

        let default_id = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .and_then(|dev| {
                let id_ptr = dev.GetId().ok()?;
                let s = id_ptr.to_string().ok();
                CoTaskMemFree(Some(id_ptr.0 as *const _));
                s
            })
            .unwrap_or_default();

        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return devices;
        };
        let count = collection.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(dev) = collection.Item(i) else {
                continue;
            };
            let Ok(id_ptr) = dev.GetId() else {
                continue;
            };
            let id = id_ptr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id_ptr.0 as *const _));
            if id.is_empty() {
                continue;
            }

            let mut name = String::new();
            if let Ok(store) = dev.OpenPropertyStore(STGM_READ) {
                if let Ok(mut prop) = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) {
                    name = prop.to_string();
                    let _ = PropVariantClear(&mut prop);
                }
            }
            if name.trim().is_empty() {
                name = "Audio Output".to_owned();
            }

            let is_default = id == default_id;
            devices.push(AudioOutputDevice {
                id,
                name,
                is_default,
            });
        }
    }
    devices
}

pub fn set_default_audio_output(device_id: &str) -> Result<(), String> {
    if device_id.trim().is_empty() {
        return Err("ID perangkat audio kosong".to_owned());
    }
    let _com = ComGuard::init_mta();
    let wide_id: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let unk: windows::core::IUnknown =
            CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)
                .map_err(|e| format!("PolicyConfig init: {e}"))?;

        let mut policy_ptr: *mut c_void = null_mut();
        let hr = windows::core::Interface::query(&unk, &IID_IPOLICY_CONFIG, &mut policy_ptr);
        if hr.is_err() || policy_ptr.is_null() {
            return Err(format!("QueryInterface IPolicyConfig gagal: {hr:?}"));
        }

        // IPolicyConfig vtable: 0=QI, 1=AddRef, 2=Release, ..., 13=SetDefaultEndpoint(this, PCWSTR, ERole)
        let vtable = *(policy_ptr as *const *const usize);
        let set_default_fn: unsafe extern "system" fn(*mut c_void, PCWSTR, u32) -> HRESULT =
            std::mem::transmute(*vtable.add(13));
        let release_fn: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*vtable.add(2));

        let mut last_hr = HRESULT(0);
        for role in 0u32..3u32 {
            // 0 = eConsole, 1 = eMultimedia, 2 = eCommunications
            let r = set_default_fn(policy_ptr, PCWSTR(wide_id.as_ptr()), role);
            if r.is_err() {
                last_hr = r;
            }
        }
        let _ = release_fn(policy_ptr);

        if last_hr.is_err() {
            Err(format!("SetDefaultEndpoint gagal: {last_hr:?}"))
        } else {
            Ok(())
        }
    }
}

pub fn set_default_endpoint_mute(mute: bool) -> Result<(), String> {
    let _com = ComGuard::init_mta();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
        let vol: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate IAudioEndpointVolume: {e}"))?;
        vol.SetMute(mute, null_mut())
            .map_err(|e| format!("SetMute({mute}): {e}"))?;
        Ok(())
    }
}

pub fn apply_laptop_mute(controls: &AudioControls, mute: bool) {
    if mute {
        if !controls.laptop_muted_by_us.load(Ordering::Acquire) {
            if set_default_endpoint_mute(true).is_ok() {
                controls.laptop_muted_by_us.store(true, Ordering::Release);
            }
        }
    } else if controls.laptop_muted_by_us.swap(false, Ordering::AcqRel) {
        let _ = set_default_endpoint_mute(false);
    }
}

pub fn restore_laptop_mute_if_needed(controls: &AudioControls) {
    if controls.laptop_muted_by_us.swap(false, Ordering::AcqRel) {
        let _ = set_default_endpoint_mute(false);
    }
}

pub fn spawn_audio_worker(
    controls: AudioControls,
) -> (
    broadcast::Sender<Arc<Vec<u8>>>,
    broadcast::Sender<Arc<OpusPacket>>,
) {
    let (tx, _rx) = broadcast::channel::<Arc<Vec<u8>>>(32);
    let (opus_tx, _opus_rx) = broadcast::channel::<Arc<OpusPacket>>(32);
    let tx_worker = tx.clone();
    let opus_tx_worker = opus_tx.clone();

    std::thread::Builder::new()
        .name("wasapi-loopback".into())
        .spawn(move || {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            }
            loop {
                if !controls.enabled.load(Ordering::Relaxed)
                    && !controls.rtc_audio_active.load(Ordering::Relaxed)
                    && !controls.ws_audio_active.load(Ordering::Relaxed)
                {
                    restore_laptop_mute_if_needed(&controls);
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                if let Err(err) = run_loopback_session(&controls, &tx_worker, &opus_tx_worker) {
                    eprintln!("[AUDIO] Loopback session ended ({err}), retrying in 600ms");
                    std::thread::sleep(Duration::from_millis(600));
                }
            }
        })
        .expect("Failed to spawn wasapi-loopback thread");

    (tx, opus_tx)
}

fn run_loopback_session(
    controls: &AudioControls,
    tx: &broadcast::Sender<Arc<Vec<u8>>>,
    opus_tx: &broadcast::Sender<Arc<OpusPacket>>,
) -> Result<(), String> {
    let _com = ComGuard::init_mta();
    let _timer = TimerPeriodGuard::new(1);
    let res = unsafe { run_loopback_inner(controls, tx, opus_tx) };
    if !controls.enabled.load(Ordering::Relaxed)
        && !controls.rtc_audio_active.load(Ordering::Relaxed)
        && !controls.ws_audio_active.load(Ordering::Relaxed)
    {
        restore_laptop_mute_if_needed(controls);
    }
    res
}

unsafe fn run_loopback_inner(
    controls: &AudioControls,
    tx: &broadcast::Sender<Arc<Vec<u8>>>,
    opus_tx: &broadcast::Sender<Arc<OpusPacket>>,
) -> Result<(), String> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;

    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;

    let audio_client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("Activate IAudioClient: {e}"))?;

    let mix_fmt_ptr = audio_client
        .GetMixFormat()
        .map_err(|e| format!("GetMixFormat: {e}"))?;
    if mix_fmt_ptr.is_null() {
        return Err("Null mix format".to_owned());
    }

    let mix_fmt = *mix_fmt_ptr;
    let src_rate = mix_fmt.nSamplesPerSec.max(8_000);
    let src_channels = mix_fmt.nChannels.max(1) as usize;
    let bits_per_sample = mix_fmt.wBitsPerSample;
    let format_tag = mix_fmt.wFormatTag;

    let is_float = if format_tag == WAVE_FORMAT_IEEE_FLOAT_TAG {
        true
    } else if format_tag == WAVE_FORMAT_PCM_TAG {
        false
    } else if format_tag == WAVE_FORMAT_EXTENSIBLE_TAG && mix_fmt.cbSize >= 22 {
        let sub_data1 = std::ptr::read_unaligned((mix_fmt_ptr as *const u8).add(24) as *const u32);
        if sub_data1 == WAVE_FORMAT_IEEE_FLOAT_TAG as u32 {
            true
        } else if sub_data1 == WAVE_FORMAT_PCM_TAG as u32 {
            false
        } else {
            bits_per_sample == 32
        }
    } else {
        bits_per_sample == 32
    };

    // 300ms shared-mode loopback buffer in 100ns units prevents DATA_DISCONTINUITY under video CPU spikes.
    // Avoid AUDCLNT_STREAMFLAGS_EVENTCALLBACK because Realtek HDA loopback drivers miss events unpredictably.
    let buffer_duration_100ns: i64 = 3_000_000;
    let init_res = audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK,
        buffer_duration_100ns,
        0,
        mix_fmt_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_fmt_ptr as *const _));
    init_res.map_err(|e| format!("IAudioClient::Initialize: {e}"))?;

    let capture_client: IAudioCaptureClient = audio_client
        .GetService()
        .map_err(|e| format!("GetService IAudioCaptureClient: {e}"))?;

    audio_client
        .Start()
        .map_err(|e| format!("IAudioClient::Start: {e}"))?;

    let mut mono_accum: Vec<i16> = Vec::with_capacity(4096);
    let mut resample_pos: f64 = 0.0;
    let mut prev_sample: f32 = 0.0;
    let step = src_rate as f64 / TARGET_SAMPLE_RATE as f64;
    let mut src_mono_buf: Vec<f32> = Vec::with_capacity(4096);
    // 30ms packets (720 samples @ 24kHz -> 372 bytes IMA-ADPCM fallback for WS clients)
    let packet_samples = (TARGET_SAMPLE_RATE as usize) * 3 / 100;
    let mut silence_hangover: u8 = 0;
    let mut adpcm_step_index: i32 = 0;

    // 48 kHz Opus state (WebRTC primary audio path — zero-alloc slice cursor, DTX, mono in UltraEco)
    let mut src_l_buf: Vec<f32> = Vec::with_capacity(4096);
    let mut src_r_buf: Vec<f32> = Vec::with_capacity(4096);
    let mut stereo_48k_accum: Vec<f32> = Vec::with_capacity(OPUS_FRAME_SAMPLES * OPUS_CHANNELS * 4);
    let mut opus_read_pos: usize = 0;
    let mut mono_48k_frame = [0.0f32; OPUS_FRAME_SAMPLES];
    let mut opus_resample_pos: f64 = 0.0;
    let mut opus_prev_l: f32 = 0.0;
    let mut opus_prev_r: f32 = 0.0;
    let opus_step = src_rate as f64 / OPUS_SAMPLE_RATE as f64;
    let mut opus_enc: Option<rusty_opus::OpusEncoder> = None;
    let mut opus_enc_channels: usize = 0;
    let mut opus_out = [0u8; 1500];
    let mut opus_ts_48k: u64 = 0;
    let mut opus_hangover: u16 = 0;
    let mut opus_in_silence = true;
    let mut prev_rtc_audio_on = false;

    while controls.enabled.load(Ordering::Relaxed)
        || controls.rtc_audio_active.load(Ordering::Relaxed)
        || controls.ws_audio_active.load(Ordering::Relaxed)
    {
        if controls.reinit.swap(false, Ordering::AcqRel) {
            let _ = audio_client.Stop();
            return Ok(());
        }

        let want_mute = controls.mute_laptop.load(Ordering::Relaxed);
        apply_laptop_mute(controls, want_mute);

        let rtc_audio_on = controls.rtc_audio_active.load(Ordering::Relaxed);
        if rtc_audio_on && !prev_rtc_audio_on {
            stereo_48k_accum.clear();
            opus_read_pos = 0;
            opus_in_silence = true;
            opus_hangover = 0;
        }
        prev_rtc_audio_on = rtc_audio_on;
        let ws_audio_on = controls.ws_audio_active.load(Ordering::Relaxed) || !rtc_audio_on;

        std::thread::sleep(Duration::from_millis(10));

        loop {
            let packet_len = match capture_client.GetNextPacketSize() {
                Ok(n) => n,
                Err(e) => {
                    let _ = audio_client.Stop();
                    return Err(format!("GetNextPacketSize: {e}"));
                }
            };
            if packet_len == 0 {
                break;
            }

            let mut data_ptr: *mut u8 = null_mut();
            let mut num_frames: u32 = 0;
            let mut flags: u32 = 0;
            if let Err(e) = capture_client.GetBuffer(
                &mut data_ptr,
                &mut num_frames,
                &mut flags,
                None,
                None,
            ) {
                let _ = audio_client.Stop();
                return Err(format!("GetBuffer: {e}"));
            }

            if num_frames > 0 && !data_ptr.is_null() {
                let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                src_l_buf.clear();
                src_r_buf.clear();
                if ws_audio_on {
                    src_mono_buf.clear();
                }

                if is_silent {
                    let nf = num_frames as usize;
                    if rtc_audio_on {
                        src_l_buf.resize(nf, 0.0);
                        src_r_buf.resize(nf, 0.0);
                    }
                    if ws_audio_on {
                        src_mono_buf.resize(nf, 0.0);
                    }
                } else if is_float && bits_per_sample == 32 {
                    let total_samples = num_frames as usize * src_channels;
                    let slice = std::slice::from_raw_parts(data_ptr as *const f32, total_samples);
                    for frame in slice.chunks_exact(src_channels) {
                        let l = frame[0];
                        let r = if src_channels >= 2 { frame[1] } else { l };
                        if rtc_audio_on {
                            src_l_buf.push(l);
                            src_r_buf.push(r);
                        }
                        if ws_audio_on {
                            let mut sum = 0.0f32;
                            for &s in frame {
                                sum += s;
                            }
                            src_mono_buf.push(sum / src_channels as f32);
                        }
                    }
                } else if !is_float && bits_per_sample == 32 {
                    let total_samples = num_frames as usize * src_channels;
                    let slice = std::slice::from_raw_parts(data_ptr as *const i32, total_samples);
                    for frame in slice.chunks_exact(src_channels) {
                        let l = frame[0] as f32 / 2_147_483_648.0;
                        let r = if src_channels >= 2 {
                            frame[1] as f32 / 2_147_483_648.0
                        } else {
                            l
                        };
                        if rtc_audio_on {
                            src_l_buf.push(l);
                            src_r_buf.push(r);
                        }
                        if ws_audio_on {
                            let mut sum = 0.0f32;
                            for &s in frame {
                                sum += s as f32 / 2_147_483_648.0;
                            }
                            src_mono_buf.push(sum / src_channels as f32);
                        }
                    }
                } else if bits_per_sample == 16 {
                    let total_samples = num_frames as usize * src_channels;
                    let slice = std::slice::from_raw_parts(data_ptr as *const i16, total_samples);
                    for frame in slice.chunks_exact(src_channels) {
                        let l = frame[0] as f32 / 32_768.0;
                        let r = if src_channels >= 2 {
                            frame[1] as f32 / 32_768.0
                        } else {
                            l
                        };
                        if rtc_audio_on {
                            src_l_buf.push(l);
                            src_r_buf.push(r);
                        }
                        if ws_audio_on {
                            let mut sum = 0.0f32;
                            for &s in frame {
                                sum += s as f32 / 32_768.0;
                            }
                            src_mono_buf.push(sum / src_channels as f32);
                        }
                    }
                }

                // WebRTC 48 kHz stereo resampling
                if rtc_audio_on && !src_l_buf.is_empty() {
                    let n = src_l_buf.len();
                    if src_rate == OPUS_SAMPLE_RATE {
                        for i in 0..n {
                            stereo_48k_accum.push(src_l_buf[i].clamp(-1.0, 1.0));
                            stereo_48k_accum.push(src_r_buf[i].clamp(-1.0, 1.0));
                        }
                    } else {
                        while opus_resample_pos < n as f64 {
                            let idx = opus_resample_pos.floor() as isize;
                            let frac = (opus_resample_pos - idx as f64) as f32;
                            let (l0, r0) = if idx < 0 {
                                (opus_prev_l, opus_prev_r)
                            } else {
                                (src_l_buf[idx as usize], src_r_buf[idx as usize])
                            };
                            let s1_idx = idx + 1;
                            let (l1, r1) = if s1_idx < 0 {
                                (opus_prev_l, opus_prev_r)
                            } else if (s1_idx as usize) < n {
                                (src_l_buf[s1_idx as usize], src_r_buf[s1_idx as usize])
                            } else {
                                (src_l_buf[n - 1], src_r_buf[n - 1])
                            };
                            stereo_48k_accum.push((l0 + (l1 - l0) * frac).clamp(-1.0, 1.0));
                            stereo_48k_accum.push((r0 + (r1 - r0) * frac).clamp(-1.0, 1.0));
                            opus_resample_pos += opus_step;
                        }
                        opus_prev_l = src_l_buf[n - 1];
                        opus_prev_r = src_r_buf[n - 1];
                        opus_resample_pos -= n as f64;
                    }
                }

                // WS ADPCM 24 kHz mono resampling (only when WS fallback needs it)
                if ws_audio_on {
                    let n = src_mono_buf.len();
                    if n > 0 {
                        while resample_pos < n as f64 {
                            let idx = resample_pos.floor() as isize;
                            let frac = (resample_pos - idx as f64) as f32;
                            let s0 = if idx < 0 {
                                prev_sample
                            } else {
                                src_mono_buf[idx as usize]
                            };
                            let s1_idx = idx + 1;
                            let s1 = if s1_idx < 0 {
                                prev_sample
                            } else if (s1_idx as usize) < n {
                                src_mono_buf[s1_idx as usize]
                            } else {
                                src_mono_buf[n - 1]
                            };
                            let sample_f = (s0 + (s1 - s0) * frac).clamp(-1.0, 1.0);
                            mono_accum.push((sample_f * 32_767.0) as i16);
                            resample_pos += step;
                        }
                        prev_sample = src_mono_buf[n - 1];
                        resample_pos -= n as f64;
                    }
                }
            }

            let _ = capture_client.ReleaseBuffer(num_frames);

            // Emit 20 ms 48 kHz Opus frames for WebRTC (zero-alloc cursor, DTX, mono 32kbps in UltraEco)
            if rtc_audio_on {
                let want_mono = controls.ultra_eco.load(Ordering::Relaxed);
                let target_ch = if want_mono { 1usize } else { OPUS_CHANNELS };
                let target_bps = if want_mono {
                    OPUS_MONO_BITRATE_BPS
                } else {
                    OPUS_STEREO_BITRATE_BPS
                };
                let opus_floats = OPUS_FRAME_SAMPLES * OPUS_CHANNELS;

                while stereo_48k_accum.len().saturating_sub(opus_read_pos) >= opus_floats {
                    let stereo_slice = &stereo_48k_accum[opus_read_pos..opus_read_pos + opus_floats];
                    opus_read_pos += opus_floats;
                    let ts_48k = opus_ts_48k;
                    opus_ts_48k = opus_ts_48k.wrapping_add(OPUS_FRAME_SAMPLES as u64);

                    let has_signal = stereo_slice.iter().any(|&s| s.abs() > 0.0003);
                    let should_send = if has_signal {
                        opus_hangover = 150; // 3.0s hangover @ 20ms
                        true
                    } else if opus_hangover > 0 {
                        opus_hangover -= 1;
                        true
                    } else {
                        opus_in_silence = true;
                        false
                    };
                    if should_send {
                        if opus_enc.is_none() || opus_enc_channels != target_ch {
                            let app = if target_ch == 2 {
                                rusty_opus::Application::RestrictedLowDelay
                            } else {
                                rusty_opus::Application::Audio
                            };
                            match rusty_opus::OpusEncoder::new(
                                OPUS_SAMPLE_RATE as i32,
                                target_ch,
                                app,
                            ) {
                                Ok(mut enc) => {
                                    let (use_fec, fec_loss) = compute_opus_fec_params(
                                        controls.packet_loss_pct.load(Ordering::Relaxed),
                                        want_mono,
                                    );
                                    enc.bitrate_bps = target_bps;
                                    enc.complexity = 3;
                                    enc.use_dtx = false;
                                    enc.use_inband_fec = use_fec;
                                    enc.packet_loss_perc = fec_loss;
                                    opus_enc = Some(enc);
                                    opus_enc_channels = target_ch;
                                    println!(
                                        "[AUDIO] WebRTC Opus 48kHz {}ch ready ({} kbps, FEC={}, loss={}%, c=3)",
                                        target_ch,
                                        target_bps / 1000,
                                        if use_fec { "on" } else { "off" },
                                        fec_loss
                                    );
                                }
                                Err(e) => {
                                    eprintln!("[AUDIO] OpusEncoder init failed: {e}");
                                    continue;
                                }
                            }
                        }
                        if let Some(enc) = opus_enc.as_mut() {
                            let (use_fec, fec_loss) = compute_opus_fec_params(
                                controls.packet_loss_pct.load(Ordering::Relaxed),
                                want_mono,
                            );
                            if enc.use_inband_fec != use_fec || enc.packet_loss_perc != fec_loss {
                                enc.use_inband_fec = use_fec;
                                enc.packet_loss_perc = fec_loss;
                            }
                            let enc_input: &[f32] = if want_mono {
                                for i in 0..OPUS_FRAME_SAMPLES {
                                    mono_48k_frame[i] =
                                        (stereo_slice[i * 2] + stereo_slice[i * 2 + 1]) * 0.5;
                                }
                                &mono_48k_frame
                            } else {
                                stereo_slice
                            };
                            match enc.encode(enc_input, OPUS_FRAME_SAMPLES, &mut opus_out) {
                                Ok(len) if len > 0 => {
                                    let talkspurt = opus_in_silence;
                                    opus_in_silence = false;
                                    let _ = opus_tx.send(Arc::new(OpusPacket {
                                        data: opus_out[..len].to_vec(),
                                        ts_48k,
                                        talkspurt,
                                    }));
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    eprintln!("[AUDIO] Opus encode error: {e}");
                                }
                            }
                        }
                    }
                }
                if opus_read_pos > 0 {
                    if opus_read_pos >= stereo_48k_accum.len() {
                        stereo_48k_accum.clear();
                    } else {
                        stereo_48k_accum.drain(..opus_read_pos);
                    }
                    opus_read_pos = 0;
                }
            } else {
                stereo_48k_accum.clear();
                opus_read_pos = 0;
            }

            if ws_audio_on {
                while mono_accum.len() >= packet_samples {
                    let chunk: Vec<i16> = mono_accum.drain(..packet_samples).collect();
                    let has_signal = chunk.iter().any(|&s| s.abs() > 10);
                    if has_signal {
                        silence_hangover = 100; // 3.0s hangover prevents dropouts during movie/music pauses
                        let pkt = encode_audio_adpcm_frame(
                            TARGET_SAMPLE_RATE,
                            1,
                            &chunk,
                            &mut adpcm_step_index,
                        );
                        let _ = tx.send(Arc::new(pkt));
                    } else if silence_hangover > 0 {
                        silence_hangover -= 1;
                        let pkt = encode_audio_adpcm_frame(
                            TARGET_SAMPLE_RATE,
                            1,
                            &chunk,
                            &mut adpcm_step_index,
                        );
                        let _ = tx.send(Arc::new(pkt));
                    }
                }
            } else {
                mono_accum.clear();
            }
        }
    }

    let _ = audio_client.Stop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_list_audio_outputs_runs() {
        let devs = list_audio_outputs();
        for d in &devs {
            assert!(!d.id.is_empty());
            assert!(!d.name.is_empty());
        }
    }

    #[test]
    fn test_opus_encoder_48k_stereo_roundtrip() {
        let mut enc = rusty_opus::OpusEncoder::new(
            OPUS_SAMPLE_RATE as i32,
            OPUS_CHANNELS,
            rusty_opus::Application::RestrictedLowDelay,
        )
        .expect("opus encoder init");
        enc.bitrate_bps = OPUS_STEREO_BITRATE_BPS;
        enc.complexity = 3;
        enc.use_dtx = false;
        enc.use_inband_fec = false;

        let mut pcm = Vec::with_capacity(OPUS_FRAME_SAMPLES * OPUS_CHANNELS);
        for i in 0..OPUS_FRAME_SAMPLES {
            let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / OPUS_SAMPLE_RATE as f32).sin()
                * 0.35;
            pcm.push(s);
            pcm.push(s);
        }
        let mut dec = rusty_opus::OpusDecoder::new(OPUS_SAMPLE_RATE as i32, OPUS_CHANNELS)
            .expect("opus decoder init");
        let mut decoded = vec![0.0f32; OPUS_FRAME_SAMPLES * OPUS_CHANNELS];
        let mut packet = [0u8; 1500];
        let t0 = std::time::Instant::now();
        for f in 0..20 {
            let len = enc
                .encode(&pcm, OPUS_FRAME_SAMPLES, &mut packet)
                .expect("opus encode");
            assert!(
                len > 10,
                "frame {f}: encoded opus packet must be >10 bytes (no 1-byte DTX artifacts), got {len}"
            );
            let frames = dec
                .decode(&packet[..len], OPUS_FRAME_SAMPLES, &mut decoded)
                .expect("opus decode");
            assert_eq!(frames, OPUS_FRAME_SAMPLES);
        }
        let elapsed = t0.elapsed();
        println!(
            "[TEST] 20x Opus 48kHz stereo (RestrictedLowDelay, c=3, DTX=off) in {:?} ({:.2} ms/frame)",
            elapsed,
            elapsed.as_secs_f64() * 1000.0 / 20.0
        );
    }

    #[test]
    fn test_opus_encoder_48k_mono_ultra_eco_dtx() {
        let mut enc = rusty_opus::OpusEncoder::new(
            OPUS_SAMPLE_RATE as i32,
            1,
            rusty_opus::Application::Audio,
        )
        .expect("mono opus encoder init");
        enc.bitrate_bps = OPUS_MONO_BITRATE_BPS;
        enc.complexity = 1;
        enc.use_dtx = true;

        let mut pcm = [0.0f32; OPUS_FRAME_SAMPLES];
        for (i, out) in pcm.iter_mut().enumerate() {
            *out = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / OPUS_SAMPLE_RATE as f32).sin()
                * 0.35;
        }
        let mut packet = [0u8; 1500];
        let len = enc
            .encode(&pcm, OPUS_FRAME_SAMPLES, &mut packet)
            .expect("mono opus encode");
        assert!(len > 0);

        let mut dec = rusty_opus::OpusDecoder::new(OPUS_SAMPLE_RATE as i32, 1)
            .expect("mono opus decoder init");
        let mut decoded = vec![0.0f32; OPUS_FRAME_SAMPLES];
        let frames = dec
            .decode(&packet[..len], OPUS_FRAME_SAMPLES, &mut decoded)
            .expect("mono opus decode");
        assert_eq!(frames, OPUS_FRAME_SAMPLES);
    }

    #[test]
    fn test_compute_opus_fec_params() {
        assert_eq!(compute_opus_fec_params(0, false), (false, 0));
        assert_eq!(compute_opus_fec_params(1, false), (false, 0));
        assert_eq!(compute_opus_fec_params(2, false), (true, 5));
        assert_eq!(compute_opus_fec_params(8, false), (true, 8));
        assert_eq!(compute_opus_fec_params(45, false), (true, 20));
        assert_eq!(compute_opus_fec_params(0, true), (true, 5));
    }
}
