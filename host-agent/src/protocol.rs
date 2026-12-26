pub mod op {
    pub const MOUSE_MOVE: u8 = 0x01;
    pub const MOUSE_BUTTON: u8 = 0x02;
    pub const MOUSE_SCROLL: u8 = 0x03;
    pub const VK_KEY: u8 = 0x04;
    pub const TEXT_UTF8: u8 = 0x05;
    pub const STREAM_CONFIG: u8 = 0x06;
    pub const RTT_PING: u8 = 0x07;
    pub const FRAME_ACK: u8 = 0x08;
    pub const SET_CODEC: u8 = 0x09;
    pub const AUDIO_CONFIG: u8 = 0x0A;
    pub const REQUEST_KEYFRAME: u8 = 0x0B;
    pub const MOUSE_ABS: u8 = 0x0C;
    pub const VIEWPORT_HINT: u8 = 0x0D;

    pub const SCREEN_FRAME: u8 = 0x10;
    pub const CURSOR_SYNC: u8 = 0x11;
    pub const RTT_PONG: u8 = 0x12;
    pub const SCREEN_PATCH: u8 = 0x13;
    pub const SCREEN_PATCH_BATCH: u8 = 0x14;
    pub const H264_FRAME: u8 = 0x15;
    pub const AUDIO_FRAME: u8 = 0x16;
    pub const CURSOR_SHAPE: u8 = 0x18;
    pub const TELEMETRY: u8 = 0x1A;
}

pub fn encode_cursor_shape(w: u16, h: u16, hot_x: u16, hot_y: u16, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + rgba.len());
    out.push(op::CURSOR_SHAPE);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&hot_x.to_le_bytes());
    out.extend_from_slice(&hot_y.to_le_bytes());
    out.extend_from_slice(rgba);
    out
}

pub fn encode_telemetry(
    blt_us: u16,
    encode_us: u16,
    bitrate_kbps: u16,
    bwe_scale_pct: u8,
    cpu_pct: u8,
    ram_pct: u8,
    batt_pct: u8,
    charging: bool,
) -> [u8; 12] {
    let b = blt_us.to_le_bytes();
    let e = encode_us.to_le_bytes();
    let br = bitrate_kbps.to_le_bytes();
    [
        op::TELEMETRY,
        b[0],
        b[1],
        e[0],
        e[1],
        br[0],
        br[1],
        bwe_scale_pct,
        cpu_pct,
        ram_pct,
        batt_pct,
        if charging { 1 } else { 0 },
    ]
}

#[derive(Debug, PartialEq)]
pub enum ClientMessage {
    MouseMove { dx: i16, dy: i16 },
    MouseAbs { x: u16, y: u16 },
    ViewportHint { max_w: u16, max_h: u16 },
    MouseButton { button: u8, action: u8 },
    MouseScroll { scroll_x: i16, scroll_y: i16 },
    VkKey { vk_code: u16, action: u8 },
    TextUtf8(String),
    StreamConfig { quality: u8, max_fps: u8 },
    RttPing { ts_ms: u32, last_rtt: u16 },
    FrameAck,
    SetCodec(u8),
    AudioConfig(bool),
    RequestKeyframe,
}

pub fn decode_client_message(data: &[u8]) -> Option<ClientMessage> {
    let opcode = *data.first()?;
    match opcode {
        op::MOUSE_MOVE => {
            if data.len() < 5 {
                return None;
            }
            let dx = i16::from_le_bytes([data[1], data[2]]);
            let dy = i16::from_le_bytes([data[3], data[4]]);
            Some(ClientMessage::MouseMove { dx, dy })
        }
        op::MOUSE_ABS => {
            if data.len() < 5 {
                return None;
            }
            let x = u16::from_le_bytes([data[1], data[2]]);
            let y = u16::from_le_bytes([data[3], data[4]]);
            Some(ClientMessage::MouseAbs { x, y })
        }
        op::VIEWPORT_HINT => {
            if data.len() < 5 {
                return None;
            }
            let max_w = u16::from_le_bytes([data[1], data[2]]);
            let max_h = u16::from_le_bytes([data[3], data[4]]);
            Some(ClientMessage::ViewportHint { max_w, max_h })
        }
        op::MOUSE_BUTTON => {
            if data.len() < 3 {
                return None;
            }
            Some(ClientMessage::MouseButton {
                button: data[1],
                action: data[2],
            })
        }
        op::MOUSE_SCROLL => {
            if data.len() < 5 {
                return None;
            }
            let scroll_x = i16::from_le_bytes([data[1], data[2]]);
            let scroll_y = i16::from_le_bytes([data[3], data[4]]);
            Some(ClientMessage::MouseScroll { scroll_x, scroll_y })
        }
        op::VK_KEY => {
            if data.len() < 4 {
                return None;
            }
            let vk_code = u16::from_le_bytes([data[1], data[2]]);
            Some(ClientMessage::VkKey {
                vk_code,
                action: data[3],
            })
        }
        op::TEXT_UTF8 => {
            if data.len() < 3 {
                return None;
            }
            let len = u16::from_le_bytes([data[1], data[2]]) as usize;
            if data.len() < 3 + len {
                return None;
            }
            let text = std::str::from_utf8(&data[3..3 + len]).ok()?.to_owned();
            Some(ClientMessage::TextUtf8(text))
        }
        op::STREAM_CONFIG => {
            if data.len() < 3 {
                return None;
            }
            Some(ClientMessage::StreamConfig {
                quality: data[1].clamp(25, 95),
                max_fps: data[2].min(60),
            })
        }
        op::RTT_PING => {
            if data.len() < 7 {
                return None;
            }
            let ts_ms = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
            let last_rtt = u16::from_le_bytes([data[5], data[6]]);
            Some(ClientMessage::RttPing { ts_ms, last_rtt })
        }
        op::FRAME_ACK => Some(ClientMessage::FrameAck),
        op::SET_CODEC => {
            if data.len() < 2 {
                return None;
            }
            Some(ClientMessage::SetCodec(data[1]))
        }
        op::AUDIO_CONFIG => {
            if data.len() < 2 {
                return None;
            }
            Some(ClientMessage::AudioConfig(data[1] != 0))
        }
        op::REQUEST_KEYFRAME => Some(ClientMessage::RequestKeyframe),
        _ => None,
    }
}

pub fn encode_screen_frame(width: u16, height: u16, jpeg_data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + jpeg_data.len());
    out.push(op::SCREEN_FRAME);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(jpeg_data);
    out
}

pub fn encode_screen_patch(
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    full_w: u16,
    full_h: u16,
    jpeg_data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + jpeg_data.len());
    out.push(op::SCREEN_PATCH);
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&full_w.to_le_bytes());
    out.extend_from_slice(&full_h.to_le_bytes());
    out.extend_from_slice(jpeg_data);
    out
}

pub fn encode_screen_patch_batch<'a>(
    full_w: u16,
    full_h: u16,
    patches: &[((u16, u16, u16, u16), &'a [u8])],
) -> Vec<u8> {
    let total_jpeg: usize = patches.iter().map(|(_, jpg)| jpg.len()).sum();
    let count = patches.len().min(u8::MAX as usize);
    let mut out = Vec::with_capacity(6 + count * 12 + total_jpeg);
    out.push(op::SCREEN_PATCH_BATCH);
    out.extend_from_slice(&full_w.to_le_bytes());
    out.extend_from_slice(&full_h.to_le_bytes());
    out.push(count as u8);
    for ((x, y, w, h), jpg) in patches.iter().take(count) {
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&(jpg.len() as u32).to_le_bytes());
        out.extend_from_slice(jpg);
    }
    out
}

pub fn encode_h264_frame(
    is_idr: bool,
    ts_ms: u32,
    width: u16,
    height: u16,
    desktop_w: u16,
    desktop_h: u16,
    annex_b: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + annex_b.len());
    out.push(op::H264_FRAME);
    out.push(if is_idr { 1 } else { 0 });
    out.extend_from_slice(&ts_ms.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&desktop_w.to_le_bytes());
    out.extend_from_slice(&desktop_h.to_le_bytes());
    out.extend_from_slice(annex_b);
    out
}

const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

#[allow(dead_code)]
pub fn encode_audio_frame(sample_rate: u32, channels: u8, pcm_i16: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(7 + pcm_i16.len() * 2);
    out.push(op::AUDIO_FRAME);
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.push(channels);
    out.push(16);
    for &s in pcm_i16 {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Self-contained 4-bit IMA-ADPCM packet:
/// [0x16, sr_le(4), channels(1), bits=4(1), init_pred_i16_le(2), init_step_idx(1), sample_count_u16_le(2), nibbles...]
pub fn encode_audio_adpcm_frame(
    sample_rate: u32,
    channels: u8,
    pcm_i16: &[i16],
    step_index: &mut i32,
) -> Vec<u8> {
    let sample_count = pcm_i16.len().min(u16::MAX as usize);
    let nibble_count = sample_count.saturating_sub(1);
    let packed_len = (nibble_count + 1) / 2;
    let mut out = Vec::with_capacity(12 + packed_len);
    out.push(op::AUDIO_FRAME);
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.push(channels);
    out.push(4);

    let init_pred = if sample_count > 0 { pcm_i16[0] } else { 0 };
    let mut predictor = init_pred as i32;
    let init_idx = (*step_index).clamp(0, 88);
    let mut idx = init_idx;

    out.extend_from_slice(&init_pred.to_le_bytes());
    out.push(init_idx as u8);
    out.extend_from_slice(&(sample_count as u16).to_le_bytes());

    let mut pending_byte: u8 = 0;
    let mut high_nibble = false;
    for &sample in pcm_i16.iter().take(sample_count).skip(1) {
        let step = IMA_STEP_TABLE[idx as usize];
        let mut diff = sample as i32 - predictor;
        let mut nibble: u8 = 0;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        let mut delta = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            delta += step;
        }
        let step2 = step >> 1;
        if diff >= step2 {
            nibble |= 2;
            diff -= step2;
            delta += step2;
        }
        let step4 = step >> 2;
        if diff >= step4 {
            nibble |= 1;
            delta += step4;
        }
        if (nibble & 8) != 0 {
            predictor -= delta;
        } else {
            predictor += delta;
        }
        predictor = predictor.clamp(-32_768, 32_767);
        idx = (idx + IMA_INDEX_TABLE[nibble as usize]).clamp(0, 88);

        if !high_nibble {
            pending_byte = nibble & 0x0F;
            high_nibble = true;
        } else {
            pending_byte |= (nibble & 0x0F) << 4;
            out.push(pending_byte);
            pending_byte = 0;
            high_nibble = false;
        }
    }
    if high_nibble {
        out.push(pending_byte);
    }
    *step_index = idx;
    out
}

#[cfg(test)]
pub fn decode_audio_adpcm_payload(pkt: &[u8]) -> Option<(u32, u8, Vec<i16>)> {
    if pkt.len() < 12 || pkt[0] != op::AUDIO_FRAME || pkt[6] != 4 {
        return None;
    }
    let sr = u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
    let ch = pkt[5];
    let mut predictor = i16::from_le_bytes([pkt[7], pkt[8]]) as i32;
    let mut idx = (pkt[9] as i32).clamp(0, 88);
    let sample_count = u16::from_le_bytes([pkt[10], pkt[11]]) as usize;
    let mut out = Vec::with_capacity(sample_count);
    if sample_count > 0 {
        out.push(predictor as i16);
    }
    let mut nibble_pos = 0usize;
    for _ in 1..sample_count {
        let byte_off = 12 + (nibble_pos >> 1);
        if byte_off >= pkt.len() {
            break;
        }
        let b = pkt[byte_off];
        let code = if (nibble_pos & 1) == 0 {
            b & 0x0F
        } else {
            (b >> 4) & 0x0F
        };
        nibble_pos += 1;
        let step = IMA_STEP_TABLE[idx as usize];
        let mut diff = step >> 3;
        if (code & 4) != 0 {
            diff += step;
        }
        if (code & 2) != 0 {
            diff += step >> 1;
        }
        if (code & 1) != 0 {
            diff += step >> 2;
        }
        if (code & 8) != 0 {
            predictor -= diff;
        } else {
            predictor += diff;
        }
        predictor = predictor.clamp(-32_768, 32_767);
        idx = (idx + IMA_INDEX_TABLE[code as usize]).clamp(0, 88);
        out.push(predictor as i16);
    }
    Some((sr, ch, out))
}

pub fn encode_cursor_sync(cursor_x: u16, cursor_y: u16) -> [u8; 5] {
    let x = cursor_x.to_le_bytes();
    let y = cursor_y.to_le_bytes();
    [op::CURSOR_SYNC, x[0], x[1], y[0], y[1]]
}

pub fn encode_rtt_pong(ts_ms: u32) -> [u8; 5] {
    let ts = ts_ms.to_le_bytes();
    [op::RTT_PONG, ts[0], ts[1], ts[2], ts[3]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_mouse_move() {
        let mut buf = [0u8; 5];
        buf[0] = op::MOUSE_MOVE;
        buf[1..3].copy_from_slice(&(-12i16).to_le_bytes());
        buf[3..5].copy_from_slice(&(340i16).to_le_bytes());
        assert_eq!(
            decode_client_message(&buf),
            Some(ClientMessage::MouseMove { dx: -12, dy: 340 })
        );
    }

    #[test]
    fn test_decode_mouse_abs() {
        let mut buf = [0u8; 5];
        buf[0] = op::MOUSE_ABS;
        buf[1..3].copy_from_slice(&1024u16.to_le_bytes());
        buf[3..5].copy_from_slice(&512u16.to_le_bytes());
        assert_eq!(
            decode_client_message(&buf),
            Some(ClientMessage::MouseAbs { x: 1024, y: 512 })
        );
        assert_eq!(decode_client_message(&[op::MOUSE_ABS, 1, 2]), None);
    }

    #[test]
    fn test_decode_viewport_hint() {
        let mut buf = [0u8; 5];
        buf[0] = op::VIEWPORT_HINT;
        buf[1..3].copy_from_slice(&768u16.to_le_bytes());
        buf[3..5].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            decode_client_message(&buf),
            Some(ClientMessage::ViewportHint { max_w: 768, max_h: 0 })
        );
        assert_eq!(decode_client_message(&[op::VIEWPORT_HINT, 1, 2]), None);
    }

    #[test]
    fn test_decode_text_utf8() {
        let text = "Halo!";
        let mut buf = vec![op::TEXT_UTF8];
        buf.extend_from_slice(&(text.len() as u16).to_le_bytes());
        buf.extend_from_slice(text.as_bytes());
        assert_eq!(
            decode_client_message(&buf),
            Some(ClientMessage::TextUtf8("Halo!".to_string()))
        );
    }

    #[test]
    fn test_encode_screen_frame() {
        let pkt = encode_screen_frame(1366, 768, &[0xff, 0xd8]);
        assert_eq!(pkt[0], op::SCREEN_FRAME);
        assert_eq!(u16::from_le_bytes([pkt[1], pkt[2]]), 1366);
        assert_eq!(u16::from_le_bytes([pkt[3], pkt[4]]), 768);
        assert_eq!(&pkt[5..], &[0xff, 0xd8]);
    }

    #[test]
    fn test_encode_screen_patch() {
        let pkt = encode_screen_patch(16, 32, 128, 64, 1366, 768, &[0xff, 0xd8]);
        assert_eq!(pkt[0], op::SCREEN_PATCH);
        assert_eq!(u16::from_le_bytes([pkt[1], pkt[2]]), 16);
        assert_eq!(u16::from_le_bytes([pkt[3], pkt[4]]), 32);
        assert_eq!(u16::from_le_bytes([pkt[5], pkt[6]]), 128);
        assert_eq!(u16::from_le_bytes([pkt[7], pkt[8]]), 64);
        assert_eq!(u16::from_le_bytes([pkt[9], pkt[10]]), 1366);
        assert_eq!(u16::from_le_bytes([pkt[11], pkt[12]]), 768);
        assert_eq!(&pkt[13..], &[0xff, 0xd8]);
    }

    #[test]
    fn test_decode_stream_config_pause() {
        let pkt = [op::STREAM_CONFIG, 36, 0];
        assert_eq!(
            decode_client_message(&pkt),
            Some(ClientMessage::StreamConfig {
                quality: 36,
                max_fps: 0
            })
        );
    }

    #[test]
    fn test_decode_frame_ack() {
        assert_eq!(
            decode_client_message(&[op::FRAME_ACK]),
            Some(ClientMessage::FrameAck)
        );
    }

    #[test]
    fn test_encode_screen_patch_batch() {
        let p1 = ((0u16, 0u16, 100u16, 50u16), &[0xffu8, 0xd8, 0x01][..]);
        let p2 = ((0u16, 50u16, 100u16, 50u16), &[0xffu8, 0xd8, 0x02, 0x03][..]);
        let pkt = encode_screen_patch_batch(1366, 768, &[p1, p2]);
        assert_eq!(pkt[0], op::SCREEN_PATCH_BATCH);
        assert_eq!(u16::from_le_bytes([pkt[1], pkt[2]]), 1366);
        assert_eq!(u16::from_le_bytes([pkt[3], pkt[4]]), 768);
        assert_eq!(pkt[5], 2);
        assert_eq!(u32::from_le_bytes([pkt[14], pkt[15], pkt[16], pkt[17]]), 3);
        assert_eq!(&pkt[18..21], &[0xff, 0xd8, 0x01]);
    }

    #[test]
    fn test_h264_and_set_codec() {
        assert_eq!(
            decode_client_message(&[op::SET_CODEC, 1]),
            Some(ClientMessage::SetCodec(1))
        );
        assert_eq!(
            decode_client_message(&[op::REQUEST_KEYFRAME]),
            Some(ClientMessage::RequestKeyframe)
        );
        let pkt = encode_h264_frame(true, 1234, 1280, 720, 1366, 768, &[0, 0, 0, 1, 0x65]);
        assert_eq!(pkt[0], op::H264_FRAME);
        assert_eq!(pkt[1], 1);
        assert_eq!(u32::from_le_bytes([pkt[2], pkt[3], pkt[4], pkt[5]]), 1234);
        assert_eq!(u16::from_le_bytes([pkt[6], pkt[7]]), 1280);
        assert_eq!(u16::from_le_bytes([pkt[8], pkt[9]]), 720);
        assert_eq!(u16::from_le_bytes([pkt[10], pkt[11]]), 1366);
        assert_eq!(u16::from_le_bytes([pkt[12], pkt[13]]), 768);
        assert_eq!(&pkt[14..], &[0, 0, 0, 1, 0x65]);
    }

    #[test]
    fn test_audio_frame_and_config() {
        assert_eq!(
            decode_client_message(&[op::AUDIO_CONFIG, 1]),
            Some(ClientMessage::AudioConfig(true))
        );
        assert_eq!(
            decode_client_message(&[op::AUDIO_CONFIG, 0]),
            Some(ClientMessage::AudioConfig(false))
        );
        let pkt = encode_audio_frame(24_000, 1, &[100, -200]);
        assert_eq!(pkt[0], op::AUDIO_FRAME);
        assert_eq!(u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]), 24_000);
        assert_eq!(pkt[5], 1);
        assert_eq!(pkt[6], 16);
        assert_eq!(i16::from_le_bytes([pkt[7], pkt[8]]), 100);
        assert_eq!(i16::from_le_bytes([pkt[9], pkt[10]]), -200);
    }

    #[test]
    fn test_audio_adpcm_roundtrip() {
        let mut pcm = Vec::with_capacity(720);
        for i in 0..720 {
            let s = ((2.0 * std::f32::consts::PI * 440.0 * i as f32 / 24_000.0).sin() * 8_000.0)
                as i16;
            pcm.push(s);
        }
        let mut step_idx = 40;
        let pkt = encode_audio_adpcm_frame(24_000, 1, &pcm, &mut step_idx);
        assert_eq!(pkt.len(), 372);
        assert_eq!(pkt[0], op::AUDIO_FRAME);
        assert_eq!(pkt[6], 4);

        let (sr, ch, decoded) = decode_audio_adpcm_payload(&pkt).expect("decode adpcm");
        assert_eq!(sr, 24_000);
        assert_eq!(ch, 1);
        assert_eq!(decoded.len(), 720);

        let mut max_err = 0i32;
        let mut sq_err = 0f64;
        for (a, b) in pcm.iter().zip(decoded.iter()).skip(24) {
            let e = (*a as i32 - *b as i32).abs();
            if e > max_err {
                max_err = e;
            }
            sq_err += (e as f64) * (e as f64);
        }
        let n = (pcm.len() - 24) as f64;
        let rms_err = (sq_err / n).sqrt();
        println!("ADPCM 440Hz: max_err={max_err}, rms_err={rms_err:.1}, end_step_idx={step_idx}");
        assert!(max_err < 450, "max_err too high: {max_err}");
        assert!(rms_err < 180.0, "rms_err too high: {rms_err}");
    }

    #[test]
    fn test_encode_cursor_shape_and_telemetry() {
        let rgba = [255u8; 16];
        let shape = encode_cursor_shape(2, 2, 1, 0, &rgba);
        assert_eq!(shape[0], op::CURSOR_SHAPE);
        assert_eq!(u16::from_le_bytes([shape[1], shape[2]]), 2);
        assert_eq!(u16::from_le_bytes([shape[3], shape[4]]), 2);
        assert_eq!(u16::from_le_bytes([shape[5], shape[6]]), 1);
        assert_eq!(u16::from_le_bytes([shape[7], shape[8]]), 0);
        assert_eq!(&shape[9..], &rgba);

        let tel = encode_telemetry(450, 8200, 2400, 92, 34, 61, 84, true);
        assert_eq!(tel[0], op::TELEMETRY);
        assert_eq!(u16::from_le_bytes([tel[1], tel[2]]), 450);
        assert_eq!(u16::from_le_bytes([tel[3], tel[4]]), 8200);
        assert_eq!(u16::from_le_bytes([tel[5], tel[6]]), 2400);
        assert_eq!(tel[7], 92);
        assert_eq!(tel[8], 34);
        assert_eq!(tel[9], 61);
        assert_eq!(tel[10], 84);
        assert_eq!(tel[11], 1);
    }
}
