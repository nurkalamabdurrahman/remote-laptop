import assert from 'node:assert/strict';
import test from 'node:test';
import { ConnectionHealthMonitor } from '../src/connectionHealth.ts';

test('normal activity keeps connection ok without reconnects', () => {
  const m = new ConnectionHealthMonitor('wifi');
  m.markConnected(1000, 0);
  assert.equal(m.evaluateTick(3500, 2.5, false, false), 'ok');
  m.markPong(4000);
  assert.equal(m.evaluateTick(6000, 5.0, false, false), 'ok');
});

test('temporary 10s lag while control or video packets arrive NEVER reconnects', () => {
  const m = new ConnectionHealthMonitor('wifi');
  m.markConnected(1000, 0);
  // Pong delayed by 10s, but cursor/telemetry activity arrives at t=6000 and t=11000
  m.markActivity(6000);
  assert.equal(m.evaluateTick(8500, 0, false, false), 'ok');
  m.markActivity(11000);
  // Even if video hasn't moved for 5s, it only soft-requests a keyframe (NEVER reconnects)
  assert.notEqual(m.evaluateTick(13500, 0, false, false), 'reconnect');
  assert.equal(m.evaluateTick(14000, 1.5, false, false), 'ok');
});

test('video stall with live control channel requests keyframe softly with 5s cooldown', () => {
  const m = new ConnectionHealthMonitor('wifi');
  m.markConnected(1000, 1.0);
  // Keep control alive so total silence never reaches 18s
  m.markActivity(2000);
  assert.equal(m.evaluateTick(2000, 1.0, false, false), 'ok');
  m.markActivity(7100);
  assert.equal(m.evaluateTick(7100, 1.0, false, false), 'request_keyframe');
  // Cooldown suppresses keyframe spam
  m.markActivity(9000);
  assert.equal(m.evaluateTick(9000, 1.0, false, false), 'ok');
  // After 5s cooldown, can request again (still NO reconnect!)
  m.markActivity(12200);
  assert.equal(m.evaluateTick(12200, 1.0, false, false), 'request_keyframe');
});

test('total silence >=18s across both video and control triggers reconnect', () => {
  const m = new ConnectionHealthMonitor('wifi');
  m.markConnected(1000, 2.0);
  // Below 18s total silence: never reconnects
  assert.equal(m.evaluateTick(17_999, 2.0, false, false), 'ok');
  // At >=18s total silence: reconnects cleanly
  assert.equal(m.evaluateTick(19_000, 2.0, false, false), 'reconnect');
});

test('hidden tab or paused video mode never triggers keyframe or reconnect', () => {
  const m = new ConnectionHealthMonitor('wifi');
  m.markConnected(1000, 2.0);
  assert.equal(m.evaluateTick(30_000, 2.0, true, false), 'ok');
  // In Pad mode video is paused, so no keyframe request; control still keeps it alive
  m.markActivity(31_000);
  assert.equal(m.evaluateTick(32_000, 2.0, false, true), 'ok');
});

test('ignores Wi-Fi signal fluctuations and only reconnects after 2 dead probes + silence', () => {
  const m = new ConnectionHealthMonitor('wifi');
  m.markConnected(1000, 0);
  // Same network type => RSSI fluctuation, skip probing
  assert.equal(m.shouldProbeOnNetworkChange('wifi'), false);
  // Real switch wifi -> cellular => allow probe
  assert.equal(m.shouldProbeOnNetworkChange('cellular'), true);

  // Single failed probe never reconnects
  assert.equal(m.recordNetProbeResult(false, 2000), false);
  // Second failure while packets are still flowing (<6s silence) still does not reconnect
  assert.equal(m.recordNetProbeResult(false, 4000), false);
  // Second+ failure with >=6s silence reconnects cleanly
  assert.equal(m.recordNetProbeResult(false, 8000), true);
  // Successful probe resets failure counter
  assert.equal(m.recordNetProbeResult(true, 9000), false);
  assert.equal(m.consecutiveProbeFails, 0);
});

test('WS canvas/JPEG mode (videoTime = -1) never spams request_keyframe while still reconnecting on 18s silence', () => {
  const m = new ConnectionHealthMonitor('wifi');
  m.markConnected(1000, -1);
  // 20 seconds of live control activity with no <video> element advancement
  for (let t = 3500; t <= 23_500; t += 2500) {
    m.markActivity(t - 500);
    assert.equal(m.evaluateTick(t, -1, false, false), 'ok');
  }
  // Once control goes completely silent for >=18s after lastActivityAt (23_000), reconnect triggers
  assert.equal(m.evaluateTick(40_999, -1, false, false), 'ok');
  assert.equal(m.evaluateTick(41_000, -1, false, false), 'reconnect');
});
