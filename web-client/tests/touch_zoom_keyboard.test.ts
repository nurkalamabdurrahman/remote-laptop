import assert from 'node:assert/strict';
import test from 'node:test';
import {
  clampPan,
  computePlayoutTargetsMs,
  computeTextDiff,
  mapClientToDesktop,
  sanitizeTouchDelta,
} from '../src/inputMath.ts';

test('clampPan keeps viewport inside screen bounds across zoom levels', () => {
  assert.deepEqual(clampPan(1, 200, -300, 400, 800), { panX: 0, panY: 0 });
  assert.deepEqual(clampPan(2, 500, -900, 400, 800), { panX: 200, panY: -400 });
  assert.deepEqual(clampPan(2, -50, 120, 400, 800), { panX: -50, panY: 120 });
  assert.deepEqual(clampPan(5, 9999, 9999, 400, 800), { panX: 500, panY: 1000 });
});

test('mapClientToDesktop handles letterbox and zoomed+panned coordinates accurately', () => {
  // 1366x768 desktop inside 360x360 box => drawW=360, drawH=202.416, top offset ~78.79
  const center = mapClientToDesktop(180, 180, 360, 360, 1366, 768, 1366, 768, 1, 0, 0);
  assert.deepEqual(center, { x: 683, y: 384 });

  // Above letterbox clamps to y=0
  const topEdge = mapClientToDesktop(0, 10, 360, 360, 1366, 768, 1366, 768, 1, 0, 0);
  assert.deepEqual(topEdge, { x: 0, y: 0 });

  // Zoom 2x with panX=90 moves center content right, so localX=180 hits left-of-center desktop pixel
  const zoomed = mapClientToDesktop(180, 180, 360, 360, 1366, 768, 1366, 768, 2, 90, 0);
  assert.ok(zoomed && zoomed.x < 683 && zoomed.x >= 500, `unexpected x=${zoomed?.x}`);
});

test('computeTextDiff handles typing, sentinel backspace, and Gboard predictive replacements', () => {
  const S = '\u200B';
  assert.deepEqual(computeTextDiff(S, `${S}h`, S), {
    deleted: 0,
    added: 'h',
    sendBackOnEmpty: false,
  });
  assert.deepEqual(computeTextDiff(`${S}halo`, `${S}hal`, S), {
    deleted: 1,
    added: '',
    sendBackOnEmpty: false,
  });
  assert.deepEqual(computeTextDiff(S, '', S), {
    deleted: 0,
    added: '',
    sendBackOnEmpty: true,
  });
  assert.deepEqual(computeTextDiff(`${S}tets`, `${S}test`, S), {
    deleted: 2,
    added: 'st',
    sendBackOnEmpty: false,
  });
  assert.deepEqual(computeTextDiff(`${S}pagi`, `${S}pagi ☕`, S), {
    deleted: 0,
    added: ' ☕',
    sendBackOnEmpty: false,
  });
});

test('computePlayoutTargetsMs handles LAN/WAN, smooth/responsive, and opt-in Lip-Sync offsets', () => {
  // At 0 ms, audioMs is null so Chrome NetEQ manages jitter buffer natively
  assert.deepEqual(computePlayoutTargetsMs('smooth', false, 0), { videoMs: 20, audioMs: null });
  assert.deepEqual(computePlayoutTargetsMs('smooth', true, 0), { videoMs: 40, audioMs: null });
  assert.deepEqual(computePlayoutTargetsMs('responsive', false, 0), { videoMs: 0, audioMs: null });
  assert.deepEqual(computePlayoutTargetsMs('responsive', true, 0), { videoMs: 15, audioMs: null });

  // Positive offset delays audio relative to video
  assert.deepEqual(computePlayoutTargetsMs('smooth', false, 60), { videoMs: 20, audioMs: 80 });
  // Negative offset delays video relative to audio (leaving audio native)
  assert.deepEqual(computePlayoutTargetsMs('smooth', false, -50), { videoMs: 70, audioMs: null });
  // Clamping to [-100, +100]
  assert.deepEqual(computePlayoutTargetsMs('smooth', true, 999), { videoMs: 40, audioMs: 140 });
  assert.deepEqual(computePlayoutTargetsMs('smooth', true, -999), { videoMs: 140, audioMs: null });
});

test('sanitizeTouchDelta passes normal swipes and rejects palm/digitizer jump spikes', () => {
  assert.deepEqual(sanitizeTouchDelta(12, -8), { dx: 12, dy: -8 });
  assert.deepEqual(sanitizeTouchDelta(120, -120), { dx: 120, dy: -120 });
  assert.deepEqual(sanitizeTouchDelta(121, 5), { dx: 0, dy: 0 });
  assert.deepEqual(sanitizeTouchDelta(2, -180), { dx: 0, dy: 0 });
  assert.deepEqual(sanitizeTouchDelta(Number.NaN, 10), { dx: 0, dy: 0 });
});
