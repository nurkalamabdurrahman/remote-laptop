export const OP = {
  MOUSE_MOVE: 0x01,
  MOUSE_BUTTON: 0x02,
  MOUSE_SCROLL: 0x03,
  VK_KEY: 0x04,
  TEXT_UTF8: 0x05,
  STREAM_CONFIG: 0x06,
  RTT_PING: 0x07,
  FRAME_ACK: 0x08,
  SET_CODEC: 0x09,
  AUDIO_CONFIG: 0x0a,
  REQUEST_KEYFRAME: 0x0b,
  MOUSE_ABS: 0x0c,
  VIEWPORT_HINT: 0x0d,
  SCREEN_FRAME: 0x10,
  CURSOR_SYNC: 0x11,
  RTT_PONG: 0x12,
  SCREEN_PATCH: 0x13,
  SCREEN_PATCH_BATCH: 0x14,
  H264_FRAME: 0x15,
  AUDIO_FRAME: 0x16,
  DESKTOP_DIMS: 0x17,
  CURSOR_SHAPE: 0x18,
  TELEMETRY: 0x1a,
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

export function encodeAudioConfig(enable: boolean): ArrayBuffer {
  return new Uint8Array([OP.AUDIO_CONFIG, enable ? 1 : 0]).buffer;
}

export function encodeRequestKeyframe(): ArrayBuffer {
  return new Uint8Array([OP.REQUEST_KEYFRAME]).buffer;
}

export function encodeMouseMove(dx: number, dy: number): ArrayBuffer {
  const buf = new ArrayBuffer(5);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.MOUSE_MOVE);
  dv.setInt16(1, clampI16(dx), true);
  dv.setInt16(3, clampI16(dy), true);
  return buf;
}

export function encodeMouseAbs(x: number, y: number): ArrayBuffer {
  const buf = new ArrayBuffer(5);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.MOUSE_ABS);
  dv.setUint16(1, Math.max(0, Math.min(65535, Math.round(x))), true);
  dv.setUint16(3, Math.max(0, Math.min(65535, Math.round(y))), true);
  return buf;
}

export function encodeViewportHint(maxW: number, maxH: number): ArrayBuffer {
  const buf = new ArrayBuffer(5);
  const dv = new DataView(buf);
  dv.setUint8(0, OP.VIEWPORT_HINT);
  dv.setUint16(1, Math.max(0, Math.min(65535, Math.round(maxW))), true);
  dv.setUint16(3, Math.max(0, Math.min(65535, Math.round(maxH))), true);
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

export function encodeSetCodec(mode: 0 | 1): ArrayBuffer {
  return new Uint8Array([OP.SET_CODEC, mode]).buffer;
}

export interface BatchPatchItem {
  x: number;
  y: number;
  w: number;
  h: number;
  jpeg: Uint8Array;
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
  | {
      type: 'patch_batch';
      fullW: number;
      fullH: number;
      patches: BatchPatchItem[];
    }
  | {
      type: 'h264';
      isIdr: boolean;
      tsMs: number;
      width: number;
      height: number;
      desktopW: number;
      desktopH: number;
      data: Uint8Array;
    }
  | { type: 'cursor'; x: number; y: number }
  | { type: 'pong'; tsMs: number }
  | { type: 'desktop_dims'; width: number; height: number }
  | {
      type: 'cursor_shape';
      width: number;
      height: number;
      hotX: number;
      hotY: number;
      rgba: Uint8Array;
    }
  | {
      type: 'telemetry';
      bltUs: number;
      encodeUs: number;
      bitrateKbps: number;
      bweScalePct: number;
      cpuPct: number;
      ramPct: number;
      battPct: number;
      charging: boolean;
    }
  | { type: 'audio'; sampleRate: number; channels: number; pcm: Int16Array }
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

  if (op === OP.SCREEN_PATCH_BATCH) {
    if (data.byteLength < 6) return null;
    const fullW = dv.getUint16(1, true);
    const fullH = dv.getUint16(3, true);
    const count = dv.getUint8(5);
    const patches: BatchPatchItem[] = [];
    let off = 6;
    for (let i = 0; i < count; i++) {
      if (off + 12 > data.byteLength) return null;
      const x = dv.getUint16(off, true);
      const y = dv.getUint16(off + 2, true);
      const w = dv.getUint16(off + 4, true);
      const h = dv.getUint16(off + 6, true);
      const len = dv.getUint32(off + 8, true);
      off += 12;
      if (off + len > data.byteLength) return null;
      patches.push({ x, y, w, h, jpeg: new Uint8Array(data, off, len) });
      off += len;
    }
    return { type: 'patch_batch', fullW, fullH, patches };
  }

  if (op === OP.H264_FRAME) {
    if (data.byteLength < 15) return null;
    const isIdr = (dv.getUint8(1) & 1) !== 0;
    const tsMs = dv.getUint32(2, true);
    const width = dv.getUint16(6, true);
    const height = dv.getUint16(8, true);
    const desktopW = dv.getUint16(10, true);
    const desktopH = dv.getUint16(12, true);
    const payload = new Uint8Array(data, 14);
    return { type: 'h264', isIdr, tsMs, width, height, desktopW, desktopH, data: payload };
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

  if (op === OP.DESKTOP_DIMS) {
    return {
      type: 'desktop_dims',
      width: dv.getUint16(1, true),
      height: dv.getUint16(3, true),
    };
  }

  if (op === OP.CURSOR_SHAPE) {
    if (data.byteLength < 9) return null;
    const width = dv.getUint16(1, true);
    const height = dv.getUint16(3, true);
    const hotX = dv.getUint16(5, true);
    const hotY = dv.getUint16(7, true);
    const need = width * height * 4;
    if (width === 0 || height === 0 || data.byteLength < 9 + need) return null;
    return {
      type: 'cursor_shape',
      width,
      height,
      hotX,
      hotY,
      rgba: new Uint8Array(data, 9, need),
    };
  }

  if (op === OP.TELEMETRY) {
    if (data.byteLength < 12) return null;
    return {
      type: 'telemetry',
      bltUs: dv.getUint16(1, true),
      encodeUs: dv.getUint16(3, true),
      bitrateKbps: dv.getUint16(5, true),
      bweScalePct: dv.getUint8(7),
      cpuPct: dv.getUint8(8),
      ramPct: dv.getUint8(9),
      battPct: dv.getUint8(10),
      charging: (dv.getUint8(11) & 1) !== 0,
    };
  }

  if (op === OP.AUDIO_FRAME) {
    if (data.byteLength < 8) return null;
    const sampleRate = dv.getUint32(1, true);
    const channels = dv.getUint8(5);
    const bits = dv.getUint8(6);
    if (bits === 4) {
      if (data.byteLength < 12) return null;
      let predictor = dv.getInt16(7, true);
      let stepIdx = Math.max(0, Math.min(88, dv.getUint8(9)));
      const sampleCount = dv.getUint16(10, true);
      const pcm = new Int16Array(sampleCount);
      if (sampleCount > 0) pcm[0] = predictor;
      let nibblePos = 0;
      for (let i = 1; i < sampleCount; i++) {
        const byteOff = 12 + (nibblePos >> 1);
        if (byteOff >= data.byteLength) break;
        const b = dv.getUint8(byteOff);
        const code = (nibblePos & 1) === 0 ? b & 0x0f : (b >> 4) & 0x0f;
        nibblePos++;
        const step = IMA_STEP_TABLE[stepIdx];
        let diff = step >> 3;
        if (code & 4) diff += step;
        if (code & 2) diff += step >> 1;
        if (code & 1) diff += step >> 2;
        if (code & 8) predictor -= diff;
        else predictor += diff;
        if (predictor > 32767) predictor = 32767;
        if (predictor < -32768) predictor = -32768;
        stepIdx += IMA_INDEX_TABLE[code];
        if (stepIdx < 0) stepIdx = 0;
        if (stepIdx > 88) stepIdx = 88;
        pcm[i] = predictor;
      }
      return { type: 'audio', sampleRate, channels, pcm };
    }
    const byteLen = data.byteLength - 7;
    const sampleCount = Math.floor(byteLen / 2);
    const pcm = new Int16Array(sampleCount);
    for (let i = 0; i < sampleCount; i++) {
      pcm[i] = dv.getInt16(7 + i * 2, true);
    }
    return { type: 'audio', sampleRate, channels, pcm };
  }

  return null;
}

const IMA_STEP_TABLE = [
  7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
  73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
  494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
  2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
  10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const IMA_INDEX_TABLE = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
