pub mod op {
    pub const MOUSE_MOVE: u8 = 0x01;
    pub const MOUSE_BUTTON: u8 = 0x02;
    pub const MOUSE_SCROLL: u8 = 0x03;
    pub const VK_KEY: u8 = 0x04;
    pub const TEXT_UTF8: u8 = 0x05;
    pub const STREAM_CONFIG: u8 = 0x06;
    pub const RTT_PING: u8 = 0x07;
    pub const FRAME_ACK: u8 = 0x08;

    pub const SCREEN_FRAME: u8 = 0x10;
    pub const CURSOR_SYNC: u8 = 0x11;
    pub const RTT_PONG: u8 = 0x12;
    pub const SCREEN_PATCH: u8 = 0x13;
}

#[derive(Debug, PartialEq)]
pub enum ClientMessage {
    MouseMove { dx: i16, dy: i16 },
    MouseButton { button: u8, action: u8 },
    MouseScroll { scroll_x: i16, scroll_y: i16 },
    VkKey { vk_code: u16, action: u8 },
    TextUtf8(String),
    StreamConfig { quality: u8, max_fps: u8 },
    RttPing { ts_ms: u32, last_rtt: u16 },
    FrameAck,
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
}
