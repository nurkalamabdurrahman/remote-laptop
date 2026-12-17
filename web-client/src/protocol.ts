export const OP = {
  MOUSE_MOVE: 0x01,
  MOUSE_BUTTON: 0x02,
  MOUSE_SCROLL: 0x03,
  VK_KEY: 0x04,
  TEXT_UTF8: 0x05,
  STREAM_CONFIG: 0x06,
  RTT_PING: 0x07,
  FRAME_ACK: 0x08,
  SCREEN_FRAME: 0x10,
  CURSOR_SYNC: 0x11,
  RTT_PONG: 0x12,
  SCREEN_PATCH: 0x13,
} as const;

export const MOUSE_BTN = {
  LEFT: 1,
  RIGHT: 2,
  MIDDLE: 3,
} as const;

export const ACTION = {
  UP: 0,
  DOWN: 1,
} as const;

const encoder = new TextEncoder();

function clampI16(v: number): number {
  return Math.max(-32768, Math.min(32767, Math.trunc(v)));
}

export function encodeMouseMove(dx: number, dy: number): ArrayBuffer {
  const buf = new ArrayBuffer(5);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.MOUSE_MOVE);
  dv.setInt16(1, clampI16(dx), true);
  dv.setInt16(3, clampI16(dy), true);
  return buf;
}

export function encodeMouseButton(button: number, action: number): ArrayBuffer {
  const buf = new ArrayBuffer(3);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.MOUSE_BUTTON);
  dv.setUint8(1, button);
  dv.setUint8(2, action);
  return buf;
}

export function encodeMouseScroll(scrollX: number, scrollY: number): ArrayBuffer {
  const buf = new ArrayBuffer(5);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.MOUSE_SCROLL);
  dv.setInt16(1, clampI16(scrollX), true);
  dv.setInt16(3, clampI16(scrollY), true);
  return buf;
}

export function encodeVkKey(vkCode: number, action: number): ArrayBuffer {
  const buf = new ArrayBuffer(4);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.VK_KEY);
  dv.setUint16(1, vkCode & 0xffff, true);
  dv.setUint8(3, action);
  return buf;
}

export function encodeTextUtf8(text: string): ArrayBuffer {
  const bytes = encoder.encode(text);
  const len = Math.min(65535, bytes.length);
  const buf = new ArrayBuffer(3 + len);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.TEXT_UTF8);
  dv.setUint16(1, len, true);
  new Uint8Array(buf, 3).set(bytes.subarray(0, len));
  return buf;
}

export function encodeStreamConfig(quality: number, maxFps: number): ArrayBuffer {
  const buf = new ArrayBuffer(3);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.STREAM_CONFIG);
  dv.setUint8(1, Math.max(25, Math.min(95, Math.round(quality))));
  dv.setUint8(2, Math.max(0, Math.min(60, Math.round(maxFps))));
  return buf;
}

export function encodeRttPing(tsMs: number, lastRttMs: number): ArrayBuffer {
  const buf = new ArrayBuffer(7);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.RTT_PING);
  dv.setUint32(1, tsMs >>> 0, true);
  dv.setUint16(5, Math.min(65535, Math.max(0, Math.round(lastRttMs))), true);
  return buf;
}

export function encodeFrameAck(): ArrayBuffer {
  return new Uint8Array([OP.FRAME_ACK]).buffer;
}

export type HostPacket =
  | { type: 'frame'; width: number; height: number; jpeg: Uint8Array }
  | {
      type: 'patch';
      x: number;
      y: number;
      w: number;
      h: number;
      fullW: number;
      fullH: number;
      jpeg: Uint8Array;
    }
  | { type: 'cursor'; x: number; y: number }
  | { type: 'pong'; tsMs: number }
  | null;

export function decodeHostPacket(data: ArrayBuffer): HostPacket {
  if (data.byteLength < 5) return null;
  const dv = new DataView(data);
  const op = dv.getUint8(0);

  if (op === OP.SCREEN_FRAME) {
    const width = dv.getUint16(1, true);
    const height = dv.getUint16(3, true);
    const jpeg = new Uint8Array(data, 5);
    return { type: 'frame', width, height, jpeg };
  }

  if (op === OP.SCREEN_PATCH) {
    if (data.byteLength < 13) return null;
    return {
      type: 'patch',
      x: dv.getUint16(1, true),
      y: dv.getUint16(3, true),
      w: dv.getUint16(5, true),
      h: dv.getUint16(7, true),
      fullW: dv.getUint16(9, true),
      fullH: dv.getUint16(11, true),
      jpeg: new Uint8Array(data, 13),
    };
  }

  if (op === OP.CURSOR_SYNC) {
    return {
      type: 'cursor',
      x: dv.getUint16(1, true),
      y: dv.getUint16(3, true),
    };
  }

  if (op === OP.RTT_PONG) {
    return {
      type: 'pong',
      tsMs: dv.getUint32(1, true),
    };
  }

  return null;
}
