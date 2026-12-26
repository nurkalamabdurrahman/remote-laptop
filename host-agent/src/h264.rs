use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;

use windows::core::{Interface, GUID, VARIANT};
use windows::Win32::Foundation::{BOOL, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_PeakConstrainedVBR,
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonMinBitRate,
    CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncH264CABACEnable,
    CODECAPI_AVEncVideoGradualIntraRefresh, CODECAPI_AVEncVideoMaxNumRefFrame,
    CODECAPI_AVEncVideoMaxQP, CODECAPI_AVEncVideoMinQP, ICodecAPI,
    IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType,
    IMFSample, IMFTransform, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFShutdown, MFStartup, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, METransformHaveOutput, METransformNeedInput,
    MFMediaType_Video, MFNominalRange_16_235, MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
    MFT_REGISTER_TYPE_INFO, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
    GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AV_ENC_MPV_GOP_SIZE: GUID =
    GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);

const E_AVENC_H264_PROFILE_BASE: u32 = 66;
const E_AVENC_H264_PROFILE_MAIN: u32 = 77;
const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES: u32 = 0x0000_0100;
const NV12_RING_SIZE: usize = 4;

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

pub fn compute_qp_bounds(bitrate: u32) -> (u32, u32) {
    if bitrate >= 2_000_000 {
        (16, 36)
    } else if bitrate >= 800_000 {
        (18, 40)
    } else {
        (22, 44)
    }
}

pub fn bgra_to_nv12(bgra: &[u8], w: u32, h: u32, nv12_out: &mut Vec<u8>) {
    let w = w as usize;
    let h = h as usize;
    let y_len = w * h;
    let uv_len = (w * h) / 2;
    let total = y_len + uv_len;
    if nv12_out.len() != total {
        nv12_out.resize(total, 128);
    }
    let (y_plane, uv_plane) = nv12_out.split_at_mut(y_len);
    let stride = w * 4;

    // BT.709 Studio Range (16-235) matching declared MF_MT_YUV_MATRIX & WebRTC VideoColorSpace
    for (src_row, y_row) in bgra.chunks_exact(stride).zip(y_plane.chunks_exact_mut(w)) {
        for (px, y_out) in src_row.chunks_exact(4).zip(y_row.iter_mut()) {
            let b = px[0] as i32;
            let g = px[1] as i32;
            let r = px[2] as i32;
            let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            *y_out = y.clamp(0, 255) as u8;
        }
    }

    for row in (0..h).step_by(2) {
        let src0 = &bgra[row * stride..(row + 1) * stride];
        let src1 = if row + 1 < h {
            &bgra[(row + 1) * stride..(row + 2) * stride]
        } else {
            src0
        };
        let uv_row = &mut uv_plane[(row / 2) * w..(row / 2 + 1) * w];
        for ((c0, c1), uv_pair) in src0
            .chunks_exact(8)
            .zip(src1.chunks_exact(8))
            .zip(uv_row.chunks_exact_mut(2))
        {
            let b = (c0[0] as i32 + c0[4] as i32 + c1[0] as i32 + c1[4] as i32 + 2) >> 2;
            let g = (c0[1] as i32 + c0[5] as i32 + c1[1] as i32 + c1[5] as i32 + 2) >> 2;
            let r = (c0[2] as i32 + c0[6] as i32 + c1[2] as i32 + c1[6] as i32 + 2) >> 2;
            let u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            uv_pair[0] = u.clamp(0, 255) as u8;
            uv_pair[1] = v.clamp(0, 255) as u8;
        }
    }
}

fn iter_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0;
    let mut nal_start: Option<usize> = None;
    while i + 3 <= data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            0
        };
        if sc_len > 0 {
            if let Some(s) = nal_start {
                if i > s {
                    nals.push(&data[s..i]);
                }
            }
            i += sc_len;
            nal_start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = nal_start {
        if s < data.len() {
            nals.push(&data[s..]);
        }
    }
    nals
}

pub fn annex_b_contains_idr(data: &[u8]) -> bool {
    iter_annex_b_nals(data)
        .into_iter()
        .any(|nal| !nal.is_empty() && (nal[0] & 0x1F) == 5)
}

fn extract_sps_pps_from_annex_b(
    data: &[u8],
    cached_sps: &mut Vec<u8>,
    cached_pps: &mut Vec<u8>,
) -> (bool, bool) {
    let mut has_sps = false;
    let mut has_pps = false;
    for nal in iter_annex_b_nals(data) {
        if nal.is_empty() {
            continue;
        }
        match nal[0] & 0x1F {
            7 => {
                cached_sps.clear();
                cached_sps.extend_from_slice(nal);
                has_sps = true;
            }
            8 => {
                cached_pps.clear();
                cached_pps.extend_from_slice(nal);
                has_pps = true;
            }
            _ => {}
        }
    }
    (has_sps, has_pps)
}

fn ensure_idr_has_sps_pps(
    data: &mut Vec<u8>,
    is_idr: bool,
    cached_sps: &mut Vec<u8>,
    cached_pps: &mut Vec<u8>,
) {
    let (has_sps, has_pps) = extract_sps_pps_from_annex_b(data, cached_sps, cached_pps);
    if !is_idr || (has_sps && has_pps) || cached_sps.is_empty() || cached_pps.is_empty() {
        return;
    }
    let mut prefix = Vec::with_capacity(8 + cached_sps.len() + cached_pps.len() + data.len());
    prefix.extend_from_slice(&[0, 0, 0, 1]);
    prefix.extend_from_slice(cached_sps);
    prefix.extend_from_slice(&[0, 0, 0, 1]);
    prefix.extend_from_slice(cached_pps);
    prefix.extend_from_slice(data);
    *data = prefix;
}

pub struct GpuNv12Converter {
    video_device: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    fps: u32,
    nv12_textures: Vec<ID3D11Texture2D>,
    out_views: Vec<ID3D11VideoProcessorOutputView>,
    ring_idx: usize,
}

impl GpuNv12Converter {
    pub fn new(
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
    ) -> Result<Self, String> {
        unsafe {
            let video_device: ID3D11VideoDevice = device
                .cast()
                .map_err(|e| format!("ID3D11VideoDevice cast: {e}"))?;
            let video_ctx: ID3D11VideoContext = ctx
                .cast()
                .map_err(|e| format!("ID3D11VideoContext cast: {e}"))?;

            let (enumerator, processor) =
                Self::create_processor(&video_device, src_w, src_h, dst_w, dst_h, fps)?;
            Self::apply_bt709_colorspace(&video_ctx, &processor);

            let mut nv12_textures = Vec::with_capacity(NV12_RING_SIZE);
            let mut out_views = Vec::with_capacity(NV12_RING_SIZE);
            for _ in 0..NV12_RING_SIZE {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: dst_w,
                    Height: dst_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut tex: Option<ID3D11Texture2D> = None;
                device
                    .CreateTexture2D(&desc, None, Some(&mut tex))
                    .map_err(|e| format!("CreateTexture2D(NV12): {e}"))?;
                let tex = tex.ok_or("CreateTexture2D(NV12) returned null")?;

                let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                };
                let mut ov: Option<ID3D11VideoProcessorOutputView> = None;
                video_device
                    .CreateVideoProcessorOutputView(&tex, &enumerator, &ov_desc, Some(&mut ov))
                    .map_err(|e| format!("CreateVideoProcessorOutputView: {e}"))?;
                let ov = ov.ok_or("CreateVideoProcessorOutputView returned null")?;

                nv12_textures.push(tex);
                out_views.push(ov);
            }

            Ok(Self {
                video_device,
                video_ctx,
                enumerator,
                processor,
                src_dims: (src_w, src_h),
                dst_dims: (dst_w, dst_h),
                fps,
                nv12_textures,
                out_views,
                ring_idx: 0,
            })
        }
    }

    unsafe fn create_processor(
        video_device: &ID3D11VideoDevice,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
    ) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor), String> {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            },
            OutputWidth: dst_w,
            OutputHeight: dst_h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let enumerator = video_device
            .CreateVideoProcessorEnumerator(&content_desc)
            .map_err(|e| format!("CreateVideoProcessorEnumerator: {e}"))?;
        let processor = video_device
            .CreateVideoProcessor(&enumerator, 0)
            .map_err(|e| format!("CreateVideoProcessor: {e}"))?;
        Ok((enumerator, processor))
    }

    unsafe fn apply_bt709_colorspace(
        video_ctx: &ID3D11VideoContext,
        processor: &ID3D11VideoProcessor,
    ) {
        if let Ok(vc1) = video_ctx.cast::<ID3D11VideoContext1>() {
            vc1.VideoProcessorSetStreamColorSpace1(
                processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            vc1.VideoProcessorSetOutputColorSpace1(
                processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
        } else {
            // RGB Full 0-255 input -> YCbCr BT.709 Studio 16-235 output
            let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            video_ctx.VideoProcessorSetStreamColorSpace(processor, 0, &in_cs);
            video_ctx.VideoProcessorSetOutputColorSpace(processor, &out_cs);
        }
    }

    pub fn dst_dims(&self) -> (u32, u32) {
        self.dst_dims
    }

    pub fn convert(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
    ) -> Result<ID3D11Texture2D, String> {
        unsafe {
            if (src_w, src_h) != self.src_dims {
                let (enumerator, processor) = Self::create_processor(
                    &self.video_device,
                    src_w,
                    src_h,
                    self.dst_dims.0,
                    self.dst_dims.1,
                    self.fps,
                )?;
                self.enumerator = enumerator;
                self.processor = processor;
                self.src_dims = (src_w, src_h);
                Self::apply_bt709_colorspace(&self.video_ctx, &self.processor);
            }

            let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut iv: Option<ID3D11VideoProcessorInputView> = None;
            self.video_device
                .CreateVideoProcessorInputView(
                    bgra_tex,
                    &self.enumerator,
                    &iv_desc,
                    Some(&mut iv),
                )
                .map_err(|e| format!("CreateVideoProcessorInputView: {e}"))?;
            let in_view = iv.ok_or("CreateVideoProcessorInputView returned null")?;

            let src_rect = RECT {
                left: 0,
                top: 0,
                right: src_w as i32,
                bottom: src_h as i32,
            };
            let dst_rect = RECT {
                left: 0,
                top: 0,
                right: self.dst_dims.0 as i32,
                bottom: self.dst_dims.1 as i32,
            };
            self.video_ctx
                .VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&src_rect));
            self.video_ctx
                .VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&dst_rect));
            self.video_ctx
                .VideoProcessorSetOutputTargetRect(&self.processor, true, Some(&dst_rect));

            let slot = self.ring_idx;
            self.ring_idx = (self.ring_idx + 1) % self.nv12_textures.len();

            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: null_mut(),
                pInputSurface: ManuallyDrop::new(Some(in_view)),
                ppFutureSurfaces: null_mut(),
                ppPastSurfacesRight: null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: null_mut(),
            };
            let blt_res = self.video_ctx.VideoProcessorBlt(
                &self.processor,
                &self.out_views[slot],
                0,
                std::slice::from_ref(&stream),
            );
            let _ = ManuallyDrop::take(&mut stream.pInputSurface);
            let _ = ManuallyDrop::take(&mut stream.pInputSurfaceRight);
            blt_res.map_err(|e| format!("VideoProcessorBlt: {e}"))?;

            Ok(self.nv12_textures[slot].clone())
        }
    }
}

pub struct MfH264Encoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    _dxgi_mgr: Option<IMFDXGIDeviceManager>,
    #[cfg_attr(not(test), allow(dead_code))]
    d3d_pair: Option<(ID3D11Device, ID3D11DeviceContext)>,
    #[cfg_attr(not(test), allow(dead_code))]
    gpu_conv: Option<GpuNv12Converter>,
    last_nv12_tex: Option<ID3D11Texture2D>,
    pending_outputs: VecDeque<(Vec<u8>, bool)>,
    cached_sps: Vec<u8>,
    cached_pps: Vec<u8>,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    frame_idx: u64,
    need_input_count: u32,
    mft_provides_samples: bool,
    nv12_buf: Vec<u8>,
    pub name: String,
    pub profile_name: &'static str,
    pub is_hardware: bool,
    pub is_zero_copy: bool,
}

impl MfH264Encoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self, String> {
        Self::new_with_d3d11(width, height, fps, bitrate, None)
    }

    pub fn new_with_d3d11(
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        d3d: Option<(&ID3D11Device, &ID3D11DeviceContext)>,
    ) -> Result<Self, String> {
        let width = (width & !1).max(16);
        let height = (height & !1).max(16);
        let fps = fps.clamp(10, 60);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| format!("MFStartup failed: {e}"))?;

            let in_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_NV12,
            };
            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };

            let flags = MFT_ENUM_FLAG_HARDWARE
                | MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_SORTANDFILTER;

            let mut activates_ptr: *mut Option<windows::Win32::Media::MediaFoundation::IMFActivate> =
                null_mut();
            let mut count: u32 = 0;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                Some(&in_info),
                Some(&out_info),
                &mut activates_ptr,
                &mut count,
            )
            .map_err(|e| format!("MFTEnumEx failed: {e}"))?;

            if count == 0 || activates_ptr.is_null() {
                if !activates_ptr.is_null() {
                    CoTaskMemFree(Some(activates_ptr as *const _));
                }
                return Err("No H.264 Media Foundation encoder found".to_owned());
            }

            let activates = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
            let mut chosen: Option<(IMFTransform, String, bool)> = None;
            let mut last_err = String::new();

            for act_opt in activates.iter() {
                let Some(act) = act_opt.as_ref() else {
                    continue;
                };
                match act.ActivateObject::<IMFTransform>() {
                    Ok(mft) => {
                        let hw = act
                            .GetStringLength(
                                &windows::Win32::Media::MediaFoundation::MFT_ENUM_HARDWARE_URL_Attribute,
                            )
                            .is_ok();
                        let name = if hw {
                            "Intel QuickSync / Hardware H.264 MFT".to_owned()
                        } else {
                            "Windows H.264 MFT".to_owned()
                        };
                        chosen = Some((mft, name, hw));
                        break;
                    }
                    Err(e) => {
                        last_err = e.to_string();
                    }
                }
            }

            for act_opt in activates.iter_mut() {
                *act_opt = None;
            }
            CoTaskMemFree(Some(activates_ptr as *const _));

            let (transform, name, is_hardware) =
                chosen.ok_or_else(|| format!("Failed to activate H.264 MFT: {last_err}"))?;

            let mut events: Option<IMFMediaEventGenerator> = None;
            let mut d3d11_aware = false;
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                    events = transform.cast::<IMFMediaEventGenerator>().ok();
                }
                d3d11_aware = attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0;
            }

            let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
            let mut d3d_pair: Option<(ID3D11Device, ID3D11DeviceContext)> = None;
            let mut is_zero_copy = false;
            if let Some((dev, ctx)) = d3d {
                if d3d11_aware {
                    let mut reset_token: u32 = 0;
                    let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
                    if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt).is_ok() {
                        if let Some(mgr) = mgr_opt {
                            if mgr.ResetDevice(dev, reset_token).is_ok()
                                && transform
                                    .ProcessMessage(
                                        MFT_MESSAGE_SET_D3D_MANAGER,
                                        mgr.as_raw() as usize,
                                    )
                                    .is_ok()
                            {
                                dxgi_mgr = Some(mgr);
                                d3d_pair = Some((dev.clone(), ctx.clone()));
                                is_zero_copy = true;
                            }
                        }
                    }
                }
            }

            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = codec_api.as_ref() {
                let _ = api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &VARIANT::from(true));
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonQualityVsSpeed,
                    &VARIANT::from(0u32),
                );
                let _ = api.SetValue(
                    &CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT,
                    &VARIANT::from(0u32),
                );
                if api
                    .SetValue(
                        &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE,
                        &VARIANT::from(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32),
                    )
                    .is_err()
                {
                    let _ = api.SetValue(
                        &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE,
                        &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
                    );
                }
                let _ = api.SetValue(&CODECAPI_AV_ENC_MPV_GOP_SIZE, &VARIANT::from(fps * 10));
                let min_bitrate = (bitrate / 4).max(150_000);
                let max_bitrate = ((bitrate as u64 * 125) / 100).clamp(350_000, 14_000_000) as u32;
                let vbv_bytes = (bitrate / 16).clamp(32_000, 512_000);
                let (min_qp, max_qp) = compute_qp_bounds(bitrate);
                let _ = api.SetValue(&CODECAPI_AVEncCommonMinBitRate, &VARIANT::from(min_bitrate));
                let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_bitrate));
                let _ = api.SetValue(&CODECAPI_AVEncCommonBufferSize, &VARIANT::from(vbv_bytes));
                let _ = api.SetValue(&CODECAPI_AVEncVideoMinQP, &VARIANT::from(min_qp));
                let _ = api.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(max_qp));
                let _ = api.SetValue(
                    &CODECAPI_AVEncVideoGradualIntraRefresh,
                    &VARIANT::from(fps.clamp(15, 60)),
                );
                let _ = api.SetValue(&CODECAPI_AVEncVideoMaxNumRefFrame, &VARIANT::from(1u32));
                let _ = api.SetValue(&CODECAPI_AVEncH264CABACEnable, &VARIANT::from(true));
            }

            let main_type = build_h264_output_type(width, height, fps, bitrate, E_AVENC_H264_PROFILE_MAIN)?;
            let profile_name = if transform.SetOutputType(0, &main_type, 0).is_ok() {
                "Main"
            } else {
                let base_type =
                    build_h264_output_type(width, height, fps, bitrate, E_AVENC_H264_PROFILE_BASE)?;
                transform
                    .SetOutputType(0, &base_type, 0)
                    .map_err(|e| format!("SetOutputType(H264) failed: {e}"))?;
                "Baseline"
            };

            let in_type = build_nv12_input_type(width, height, fps)?;
            transform
                .SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SetInputType(NV12) failed: {e}"))?;

            let out_info_flags = transform
                .GetOutputStreamInfo(0)
                .unwrap_or(MFT_OUTPUT_STREAM_INFO::default());
            let mft_provides_samples =
                (out_info_flags.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES) != 0;

            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            Ok(Self {
                transform,
                events,
                codec_api,
                _dxgi_mgr: dxgi_mgr,
                d3d_pair,
                gpu_conv: None,
                last_nv12_tex: None,
                pending_outputs: VecDeque::new(),
                cached_sps: Vec::new(),
                cached_pps: Vec::new(),
                width,
                height,
                fps,
                bitrate,
                frame_idx: 0,
                need_input_count: 0,
                mft_provides_samples,
                nv12_buf: Vec::new(),
                name,
                profile_name,
                is_hardware,
                is_zero_copy,
            })
        }
    }

    pub fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn has_cached_nv12(&self) -> bool {
        self.last_nv12_tex.is_some()
    }

    pub fn pop_pending_output(&mut self) -> Option<(Vec<u8>, bool)> {
        self.pending_outputs.pop_front()
    }

    pub fn set_bitrate_live(&mut self, next_bitrate: u32) -> bool {
        let clamped = next_bitrate.clamp(250_000, 12_000_000);
        let Some(api) = self.codec_api.as_ref() else {
            return false;
        };
        let ok = unsafe {
            api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(clamped))
                .is_ok()
        };
        if ok {
            self.bitrate = clamped;
            let min_bitrate = (clamped / 4).max(150_000);
            let max_bitrate = ((clamped as u64 * 125) / 100).clamp(350_000, 14_000_000) as u32;
            let (min_qp, max_qp) = compute_qp_bounds(clamped);
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVEncCommonMinBitRate, &VARIANT::from(min_bitrate));
                let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_bitrate));
                let _ = api.SetValue(&CODECAPI_AVEncVideoMinQP, &VARIANT::from(min_qp));
                let _ = api.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(max_qp));
            }
        }
        ok
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn encode_d3d11_bgra(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        force_idr: bool,
    ) -> Result<(Vec<u8>, bool), String> {
        if !self.is_zero_copy {
            return Err("Encoder not initialized for D3D11 zero-copy".to_owned());
        }
        if self.gpu_conv.is_none() {
            let (dev, ctx) = self
                .d3d_pair
                .as_ref()
                .ok_or("Missing D3D11 device pair")?;
            self.gpu_conv = Some(GpuNv12Converter::new(
                dev,
                ctx,
                src_w,
                src_h,
                self.width,
                self.height,
                self.fps,
            )?);
        }
        let conv = self.gpu_conv.as_mut().unwrap();
        let nv12_tex = conv.convert(bgra_tex, src_w, src_h)?;
        self.last_nv12_tex = Some(nv12_tex.clone());
        self.submit_d3d11_sample(&nv12_tex, force_idr)
    }

    pub fn encode_d3d11_nv12(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<(Vec<u8>, bool), String> {
        if !self.is_zero_copy {
            return Err("Encoder not initialized for D3D11 zero-copy".to_owned());
        }
        self.last_nv12_tex = Some(nv12_tex.clone());
        self.submit_d3d11_sample(nv12_tex, force_idr)
    }

    pub fn encode_d3d11_cached(&mut self, force_idr: bool) -> Result<(Vec<u8>, bool), String> {
        let nv12_tex = self
            .last_nv12_tex
            .clone()
            .ok_or("No cached NV12 GPU texture")?;
        self.submit_d3d11_sample(&nv12_tex, force_idr)
    }

    fn submit_d3d11_sample(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<(Vec<u8>, bool), String> {
        unsafe {
            let sample = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
            let buf: IMFMediaBuffer = MFCreateDXGISurfaceBuffer(
                &<ID3D11Texture2D as Interface>::IID,
                nv12_tex,
                0,
                false,
            )
            .map_err(|e| format!("MFCreateDXGISurfaceBuffer: {e}"))?;
            let _ = sample.AddBuffer(&buf);
            self.submit_sample(sample, force_idr)
        }
    }

    pub fn encode_bgra(&mut self, bgra: &[u8], force_idr: bool) -> Result<(Vec<u8>, bool), String> {
        bgra_to_nv12(bgra, self.width, self.height, &mut self.nv12_buf);
        self.encode_cached_nv12(force_idr)
    }

    pub fn encode_cached_nv12(&mut self, force_idr: bool) -> Result<(Vec<u8>, bool), String> {
        unsafe {
            let sample = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
            let buf = MFCreateMemoryBuffer(self.nv12_buf.len() as u32)
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;

            let mut dst_ptr: *mut u8 = null_mut();
            buf.Lock(&mut dst_ptr, None, None)
                .map_err(|e| format!("Buffer Lock: {e}"))?;
            std::ptr::copy_nonoverlapping(self.nv12_buf.as_ptr(), dst_ptr, self.nv12_buf.len());
            let _ = buf.Unlock();
            let _ = buf.SetCurrentLength(self.nv12_buf.len() as u32);
            let _ = sample.AddBuffer(&buf);
            self.submit_sample(sample, force_idr)
        }
    }

    unsafe fn submit_sample(
        &mut self,
        sample: IMFSample,
        force_idr: bool,
    ) -> Result<(Vec<u8>, bool), String> {
        if force_idr {
            if let Some(api) = self.codec_api.as_ref() {
                let _ = api.SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &VARIANT::from(1u32));
            }
        }

        let dur_100ns = 10_000_000i64 / self.fps as i64;
        let pts_100ns = self.frame_idx as i64 * dur_100ns;
        self.frame_idx = self.frame_idx.wrapping_add(1);
        let _ = sample.SetSampleTime(pts_100ns);
        let _ = sample.SetSampleDuration(dur_100ns);

        if let Some(ev_gen) = self.events.clone() {
            while self.need_input_count == 0 {
                let ev = ev_gen
                    .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                    .map_err(|e| format!("GetEvent(NeedInput): {e}"))?;
                let ev_type = ev.GetType().map_err(|e| format!("Event GetType: {e}"))?;
                if ev_type == METransformNeedInput.0 as u32 {
                    self.need_input_count += 1;
                } else if ev_type == METransformHaveOutput.0 as u32 {
                    if let Ok(Some(mut chunk)) = self.drain_one_output() {
                        if !chunk.is_empty() {
                            let is_idr = annex_b_contains_idr(&chunk);
                            ensure_idr_has_sps_pps(
                                &mut chunk,
                                is_idr,
                                &mut self.cached_sps,
                                &mut self.cached_pps,
                            );
                            self.pending_outputs.push_back((chunk, is_idr));
                        }
                    }
                }
            }
            self.need_input_count -= 1;
        }

        self.transform
            .ProcessInput(0, &sample, 0)
            .map_err(|e| format!("ProcessInput: {e}"))?;

        let mut out_bytes = Vec::new();
        if let Some(ev_gen) = self.events.clone() {
            loop {
                let ev = ev_gen
                    .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                    .map_err(|e| format!("GetEvent(HaveOutput): {e}"))?;
                let ev_type = ev.GetType().map_err(|e| format!("Event GetType: {e}"))?;
                if ev_type == METransformHaveOutput.0 as u32 {
                    if let Some(chunk) = self.drain_one_output()? {
                        out_bytes.extend_from_slice(&chunk);
                        break;
                    }
                } else if ev_type == METransformNeedInput.0 as u32 {
                    self.need_input_count += 1;
                    break;
                }
            }
        } else {
            for _ in 0..4 {
                match self.drain_one_output() {
                    Ok(Some(chunk)) => {
                        out_bytes.extend_from_slice(&chunk);
                        break;
                    }
                    Ok(None) => break,
                    Err(e) if e.contains("NEED_MORE_INPUT") => break,
                    Err(e) => return Err(e),
                }
            }
        }

        let is_idr = annex_b_contains_idr(&out_bytes);
        if !out_bytes.is_empty() {
            ensure_idr_has_sps_pps(&mut out_bytes, is_idr, &mut self.cached_sps, &mut self.cached_pps);
        }
        Ok((out_bytes, is_idr))
    }

    unsafe fn drain_one_output(&mut self) -> Result<Option<Vec<u8>>, String> {
        let mut out_sample: Option<IMFSample> = None;
        if !self.mft_provides_samples {
            let s = MFCreateSample().map_err(|e| format!("Out MFCreateSample: {e}"))?;
            let min_buf = ((self.width * self.height * 3) / 2).max(256 * 1024);
            let b = MFCreateMemoryBuffer(min_buf)
                .map_err(|e| format!("Out MFCreateMemoryBuffer: {e}"))?;
            let _ = s.AddBuffer(&b);
            out_sample = Some(s);
        }

        let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(out_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];

        let mut status: u32 = 0;
        let hr = self.transform.ProcessOutput(0, &mut out_buf, &mut status);
        let produced = ManuallyDrop::take(&mut out_buf[0].pSample);
        let _ev = ManuallyDrop::take(&mut out_buf[0].pEvents);

        if let Err(err) = hr {
            let code = err.code();
            if code == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Err("NEED_MORE_INPUT".to_owned());
            }
            if code == MF_E_TRANSFORM_STREAM_CHANGE {
                if let Ok(new_out) = self.transform.GetOutputAvailableType(0, 0) {
                    let _ = self.transform.SetOutputType(0, &new_out, 0);
                }
                return Ok(None);
            }
            return Err(format!("ProcessOutput failed: {err}"));
        }

        let Some(sample) = produced else {
            return Ok(None);
        };
        let contiguous: IMFMediaBuffer = sample
            .ConvertToContiguousBuffer()
            .map_err(|e| format!("ConvertToContiguousBuffer: {e}"))?;

        let mut ptr: *mut u8 = null_mut();
        let mut len: u32 = 0;
        contiguous
            .Lock(&mut ptr, None, Some(&mut len))
            .map_err(|e| format!("Output Lock: {e}"))?;
        let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        let _ = contiguous.Unlock();
        Ok(Some(data))
    }
}

impl Drop for MfH264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = MFShutdown();
        }
    }
}

unsafe fn build_h264_output_type(
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    profile: u32,
) -> Result<IMFMediaType, String> {
    let mt = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(out): {e}"))?;
    let attrs: IMFAttributes = mt.cast().map_err(|e| e.to_string())?;
    attrs
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    attrs
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT32(&MF_MT_MPEG2_PROFILE, profile)
        .map_err(|e| e.to_string())?;
    let _ = attrs.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
    let _ = attrs.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = attrs.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    let _ = attrs.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    Ok(mt)
}

unsafe fn build_nv12_input_type(
    width: u32,
    height: u32,
    fps: u32,
) -> Result<IMFMediaType, String> {
    let mt = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(in): {e}"))?;
    let attrs: IMFAttributes = mt.cast().map_err(|e| e.to_string())?;
    attrs
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    attrs
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
        .map_err(|e| e.to_string())?;
    attrs
        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
        .map_err(|e| e.to_string())?;
    let _ = attrs.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
    let _ = attrs.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = attrs.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    let _ = attrs.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    Ok(mt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    #[test]
    fn test_bgra_to_nv12_size_and_values() {
        let w = 64u32;
        let h = 36u32;
        let bgra = vec![128u8; (w * h * 4) as usize];
        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, w, h, &mut nv12);
        assert_eq!(nv12.len(), (w * h * 3 / 2) as usize);
    }

    #[test]
    fn test_pending_output_queue_fifo() {
        let mut q: VecDeque<(Vec<u8>, bool)> = VecDeque::new();
        assert!(q.pop_front().is_none());
        q.push_back((vec![1, 2], true));
        q.push_back((vec![3, 4], false));
        assert_eq!(q.pop_front(), Some((vec![1, 2], true)));
        assert_eq!(q.pop_front(), Some((vec![3, 4], false)));
        assert!(q.pop_front().is_none());
    }

    #[test]
    fn test_mf_h264_encoder_produces_idr_and_pframe() {
        let w = 956u32;
        let h = 536u32;
        let mut enc = MfH264Encoder::new(w, h, 30, 1_500_000).expect("MF H.264 encoder init");
        println!(
            "Activated encoder: {} (hw={}, profile={})",
            enc.name, enc.is_hardware, enc.profile_name
        );

        let mut bgra = vec![40u8; (w * h * 4) as usize];
        let t0 = Instant::now();
        for f in 0..5u8 {
            for y in 100..300 {
                for x in (100 + f as usize * 30)..(300 + f as usize * 30) {
                    let i = (y * w as usize + x) * 4;
                    bgra[i] = 20;
                    bgra[i + 1] = 180;
                    bgra[i + 2] = 240;
                    bgra[i + 3] = 255;
                }
            }
            let (bytes, is_idr) = enc.encode_bgra(&bgra, f == 0).expect("encode_bgra");
            println!("  frame #{f}: len={}B is_idr={is_idr}", bytes.len());
            if f == 0 {
                assert!(is_idr, "First frame must be IDR");
            }
            assert!(!bytes.is_empty());
        }
        let elapsed = t0.elapsed();
        println!(
            "5 CPU-path frames (956x536) encoded in {:?} ({:.1}ms/frame)",
            elapsed,
            elapsed.as_secs_f64() * 200.0
        );
    }

    #[test]
    fn test_zero_copy_d3d11_h264_main_profile_encode() {
        unsafe {
            let mut dev_opt: Option<ID3D11Device> = None;
            let mut ctx_opt: Option<ID3D11DeviceContext> = None;
            let levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev_opt),
                None,
                Some(&mut ctx_opt),
            )
            .expect("D3D11CreateDevice(VIDEO_SUPPORT)");
            let dev = dev_opt.unwrap();
            let ctx = ctx_opt.unwrap();
            if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let w = 1366u32;
            let h = 768u32;
            let mut pixels = vec![64u8; (w * h * 4) as usize];
            for y in 120..420 {
                for x in 200..600 {
                    let i = ((y * w + x) * 4) as usize;
                    pixels[i] = 20;
                    pixels[i + 1] = 200;
                    pixels[i + 2] = 245;
                    pixels[i + 3] = 255;
                }
            }
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr() as *const _,
                SysMemPitch: w * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex_opt: Option<ID3D11Texture2D> = None;
            dev.CreateTexture2D(&tex_desc, Some(&init), Some(&mut tex_opt))
                .expect("CreateTexture2D(BGRA)");
            let bgra_tex = tex_opt.unwrap();

            let mut enc = MfH264Encoder::new_with_d3d11(w, h, 30, 3_000_000, Some((&dev, &ctx)))
                .expect("new_with_d3d11");
            println!(
                "Zero-copy encoder: {} (hw={}, zero_copy={}, profile={})",
                enc.name, enc.is_hardware, enc.is_zero_copy, enc.profile_name
            );
            assert!(enc.is_hardware, "Expected hardware H.264 encoder");
            assert!(enc.is_zero_copy, "Expected D3D11 zero-copy mode");

            let t0 = Instant::now();
            let mut got_idr = false;
            let mut idr_has_sps = false;
            let mut idr_has_pps = false;
            for f in 0..10u32 {
                let (mut bytes, mut is_idr) = enc
                    .encode_d3d11_bgra(&bgra_tex, w, h, f == 0)
                    .expect("encode_d3d11_bgra");
                if bytes.is_empty() {
                    let (b2, idr2) = enc.encode_d3d11_cached(false).expect("encode_d3d11_cached");
                    bytes = b2;
                    is_idr = idr2;
                }
                if is_idr {
                    got_idr = true;
                    for nal in iter_annex_b_nals(&bytes) {
                        if !nal.is_empty() && (nal[0] & 0x1F) == 7 {
                            idr_has_sps = true;
                        }
                        if !nal.is_empty() && (nal[0] & 0x1F) == 8 {
                            idr_has_pps = true;
                        }
                    }
                }
                println!("  zc frame #{f}: len={}B is_idr={is_idr}", bytes.len());
            }
            let elapsed = t0.elapsed();
            println!(
                "10 ZERO-COPY frames (1366x768) encoded in {:?} ({:.1}ms/frame)",
                elapsed,
                elapsed.as_secs_f64() * 100.0
            );
            assert!(got_idr, "Expected IDR frame");
            assert!(idr_has_sps && idr_has_pps, "IDR must contain SPS and PPS");
        }
    }

    #[test]
    fn test_compute_qp_bounds_and_bt709_nv12() {
        assert_eq!(compute_qp_bounds(4_500_000), (16, 36));
        assert_eq!(compute_qp_bounds(2_000_000), (16, 36));
        assert_eq!(compute_qp_bounds(950_000), (18, 40));
        assert_eq!(compute_qp_bounds(420_000), (22, 44));

        // Pure green (R=0, G=255, B=0) in BGRA -> BT.709 Studio Y ≈ 172 (vs BT.601 ≈ 144)
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[1] = 255;
            px[3] = 255;
        }
        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, 4, 4, &mut nv12);
        assert!((170..=175).contains(&nv12[0]), "expected BT.709 green Y~172, got {}", nv12[0]);
    }
}
