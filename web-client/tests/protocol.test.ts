import assert from 'node:assert/strict';
import test from 'node:test';
import {
  ACTION,
  MOUSE_BTN,
  OP,
  decodeHostPacket,
  encodeAudioConfig,
  encodeFrameAck,
  encodeMouseAbs,
  encodeMouseButton,
  encodeMouseMove,
  encodeMouseScroll,
  encodeRequestKeyframe,
  encodeRttPing,
  encodeSetCodec,
  encodeStreamConfig,
  encodeTextUtf8,
  encodeViewportHint,
  encodeVkKey,
} from '../src/protocol.ts';

test('encodes mouse, keyboard, and control messages accurately', () => {
  const move = new DataView(encodeMouseMove(99999, -99999));
  assert.equal(move.getUint8(0), OP.MOUSE_MOVE);
  assert.equal(move.getInt16(1, true), 32767);
  assert.equal(move.getInt16(3, true), -32768);

  const abs = new DataView(encodeMouseAbs(1365.4, 767.6));
  assert.equal(abs.getUint8(0), OP.MOUSE_ABS);
  assert.equal(abs.getUint16(1, true), 1365);
  assert.equal(abs.getUint16(3, true), 768);

  const btn = new Uint8Array(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.DOWN));
  assert.deepEqual([...btn], [OP.MOUSE_BUTTON, 2, 1]);

  const scroll = new DataView(encodeMouseScroll(-120, 240));
  assert.equal(scroll.getUint8(0), OP.MOUSE_SCROLL);
  assert.equal(scroll.getInt16(1, true), -120);
  assert.equal(scroll.getInt16(3, true), 240);

  const vk = new DataView(encodeVkKey(0x1b, ACTION.UP));
  assert.equal(vk.getUint8(0), OP.VK_KEY);
  assert.equal(vk.getUint16(1, true), 0x1b);
  assert.equal(vk.getUint8(3), 0);

  const utf8Buf = encodeTextUtf8('Halo 🚀');
  const utf8Dv = new DataView(utf8Buf);
  const len = utf8Dv.getUint16(1, true);
  assert.equal(utf8Dv.getUint8(0), OP.TEXT_UTF8);
  assert.equal(new TextDecoder().decode(new Uint8Array(utf8Buf, 3, len)), 'Halo 🚀');

  assert.deepEqual([...new Uint8Array(encodeStreamConfig(10, 90))], [OP.STREAM_CONFIG, 25, 60]);
  assert.deepEqual([...new Uint8Array(encodeAudioConfig(true))], [OP.AUDIO_CONFIG, 1]);
  assert.deepEqual([...new Uint8Array(encodeRequestKeyframe())], [OP.REQUEST_KEYFRAME]);
  assert.deepEqual([...new Uint8Array(encodeSetCodec(1))], [OP.SET_CODEC, 1]);
  assert.deepEqual([...new Uint8Array(encodeFrameAck())], [OP.FRAME_ACK]);

  const ping = new DataView(encodeRttPing(0x12345678, 42));
  assert.equal(ping.getUint8(0), OP.RTT_PING);
  assert.equal(ping.getUint32(1, true), 0x12345678);
  assert.equal(ping.getUint16(5, true), 42);

  const vp = new DataView(encodeViewportHint(1024, 576));
  assert.equal(vp.getUint8(0), OP.VIEWPORT_HINT);
  assert.equal(vp.getUint16(1, true), 1024);
  assert.equal(vp.getUint16(3, true), 576);
});

test('decodes video, cursor, telemetry, pong, and desktop_dims packets', () => {
  // SCREEN_FRAME
  const frameBuf = new ArrayBuffer(7);
  const fdv = new DataView(frameBuf);
  fdv.setUint8(0, OP.SCREEN_FRAME);
  fdv.setUint16(1, 1366, true);
  fdv.setUint16(3, 768, true);
  fdv.setUint8(5, 0xff);
  fdv.setUint8(6, 0xd8);
  const frame = decodeHostPacket(frameBuf);
  assert.equal(frame?.type, 'frame');
  if (frame?.type === 'frame') {
    assert.equal(frame.width, 1366);
    assert.equal(frame.height, 768);
    assert.deepEqual([...frame.jpeg], [0xff, 0xd8]);
  }

  // SCREEN_PATCH
  const patchBuf = new ArrayBuffer(15);
  const pdv = new DataView(patchBuf);
  pdv.setUint8(0, OP.SCREEN_PATCH);
  pdv.setUint16(1, 10, true);
  pdv.setUint16(3, 20, true);
  pdv.setUint16(5, 100, true);
  pdv.setUint16(7, 50, true);
  pdv.setUint16(9, 1366, true);
  pdv.setUint16(11, 768, true);
  pdv.setUint8(13, 0xff);
  pdv.setUint8(14, 0xd9);
  const patch = decodeHostPacket(patchBuf);
  assert.equal(patch?.type, 'patch');
  if (patch?.type === 'patch') {
    assert.equal(patch.x, 10);
    assert.equal(patch.y, 20);
    assert.equal(patch.w, 100);
    assert.equal(patch.h, 50);
  }

  // SCREEN_PATCH_BATCH
  const batchBuf = new ArrayBuffer(6 + 12 + 2);
  const bdv = new DataView(batchBuf);
  bdv.setUint8(0, OP.SCREEN_PATCH_BATCH);
  bdv.setUint16(1, 1366, true);
  bdv.setUint16(3, 768, true);
  bdv.setUint8(5, 1);
  bdv.setUint16(6, 0, true);
  bdv.setUint16(8, 0, true);
  bdv.setUint16(10, 64, true);
  bdv.setUint16(12, 32, true);
  bdv.setUint32(14, 2, true);
  bdv.setUint8(18, 0xaa);
  bdv.setUint8(19, 0xbb);
  const batch = decodeHostPacket(batchBuf);
  assert.equal(batch?.type, 'patch_batch');
  if (batch?.type === 'patch_batch') {
    assert.equal(batch.patches.length, 1);
    assert.deepEqual([...batch.patches[0].jpeg], [0xaa, 0xbb]);
  }

  // H264_FRAME
  const h264Buf = new ArrayBuffer(18);
  const hdv = new DataView(h264Buf);
  hdv.setUint8(0, OP.H264_FRAME);
  hdv.setUint8(1, 1);
  hdv.setUint32(2, 5555, true);
  hdv.setUint16(6, 1280, true);
  hdv.setUint16(8, 720, true);
  hdv.setUint16(10, 1366, true);
  hdv.setUint16(12, 768, true);
  new Uint8Array(h264Buf, 14).set([0, 0, 0, 1]);
  const h264 = decodeHostPacket(h264Buf);
  assert.equal(h264?.type, 'h264');
  if (h264?.type === 'h264') {
    assert.equal(h264.isIdr, true);
    assert.equal(h264.tsMs, 5555);
    assert.equal(h264.desktopW, 1366);
  }

  // CURSOR_SYNC & CURSOR_SHAPE
  const curBuf = new ArrayBuffer(5);
  const cdv = new DataView(curBuf);
  cdv.setUint8(0, OP.CURSOR_SYNC);
  cdv.setUint16(1, 321, true);
  cdv.setUint16(3, 654, true);
  assert.deepEqual(decodeHostPacket(curBuf), { type: 'cursor', x: 321, y: 654 });

  const shapeBuf = new ArrayBuffer(9 + 4);
  const sdv = new DataView(shapeBuf);
  sdv.setUint8(0, OP.CURSOR_SHAPE);
  sdv.setUint16(1, 1, true);
  sdv.setUint16(3, 1, true);
  sdv.setUint16(5, 0, true);
  sdv.setUint16(7, 0, true);
  new Uint8Array(shapeBuf, 9).set([10, 20, 30, 255]);
  const shape = decodeHostPacket(shapeBuf);
  assert.equal(shape?.type, 'cursor_shape');

  // TELEMETRY
  const telBuf = new ArrayBuffer(12);
  const tdv = new DataView(telBuf);
  tdv.setUint8(0, OP.TELEMETRY);
  tdv.setUint16(1, 450, true);
  tdv.setUint16(3, 12000, true);
  tdv.setUint16(5, 2400, true);
  tdv.setUint8(7, 92);
  tdv.setUint8(8, 35);
  tdv.setUint8(9, 68);
  tdv.setUint8(10, 81);
  tdv.setUint8(11, 1);
  assert.deepEqual(decodeHostPacket(telBuf), {
    type: 'telemetry',
    bltUs: 450,
    encodeUs: 12000,
    bitrateKbps: 2400,
    bweScalePct: 92,
    cpuPct: 35,
    ramPct: 68,
    battPct: 81,
    charging: true,
  });

  // RTT_PONG & DESKTOP_DIMS
  const pongBuf = new ArrayBuffer(5);
  new DataView(pongBuf).setUint8(0, OP.RTT_PONG);
  new DataView(pongBuf).setUint32(1, 7777, true);
  assert.deepEqual(decodeHostPacket(pongBuf), { type: 'pong', tsMs: 7777 });

  const dimsBuf = new ArrayBuffer(5);
  const ddv = new DataView(dimsBuf);
  ddv.setUint8(0, OP.DESKTOP_DIMS);
  ddv.setUint16(1, 1920, true);
  ddv.setUint16(3, 1080, true);
  assert.deepEqual(decodeHostPacket(dimsBuf), { type: 'desktop_dims', width: 1920, height: 1080 });
});

test('decodes 16-bit PCM and 4-bit IMA-ADPCM audio and rejects truncated packets', () => {
  // 16-bit PCM
  const pcmBuf = new ArrayBuffer(11);
  const pdv = new DataView(pcmBuf);
  pdv.setUint8(0, OP.AUDIO_FRAME);
  pdv.setUint32(1, 24000, true);
  pdv.setUint8(5, 1);
  pdv.setUint8(6, 16);
  pdv.setInt16(7, 1000, true);
  pdv.setInt16(9, -1000, true);
  const pcmPkt = decodeHostPacket(pcmBuf);
  assert.equal(pcmPkt?.type, 'audio');
  if (pcmPkt?.type === 'audio') {
    assert.deepEqual([...pcmPkt.pcm], [1000, -1000]);
  }

  // 4-bit IMA-ADPCM
  const adpcmBuf = new ArrayBuffer(14);
  const adv = new DataView(adpcmBuf);
  adv.setUint8(0, OP.AUDIO_FRAME);
  adv.setUint32(1, 24000, true);
  adv.setUint8(5, 1);
  adv.setUint8(6, 4);
  adv.setInt16(7, 100, true);
  adv.setUint8(9, 10);
  adv.setUint16(10, 5, true);
  adv.setUint8(12, 0x32);
  adv.setUint8(13, 0x91);
  const adpcmPkt = decodeHostPacket(adpcmBuf);
  assert.equal(adpcmPkt?.type, 'audio');
  if (adpcmPkt?.type === 'audio') {
    assert.equal(adpcmPkt.pcm.length, 5);
    assert.equal(adpcmPkt.pcm[0], 100);
  }

  // Rejects corrupted/truncated/unknown opcodes
  assert.equal(decodeHostPacket(new ArrayBuffer(2)), null);
  assert.equal(decodeHostPacket(new Uint8Array([0x99, 0, 0, 0, 0]).buffer), null);
  assert.equal(decodeHostPacket(new Uint8Array([OP.SCREEN_PATCH, 0, 0, 0, 0]).buffer), null);
  assert.equal(decodeHostPacket(new Uint8Array([OP.H264_FRAME, 0, 0, 0, 0]).buffer), null);
  assert.equal(decodeHostPacket(new Uint8Array([OP.AUDIO_FRAME, 0, 0, 0, 0]).buffer), null);
});
