import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import express from 'express';
import QRCode from 'qrcode';
import { WebSocketServer, WebSocket } from 'ws';
import { getLanInterfaces } from './network.js';
import {
  createTrustedDevice,
  findByToken,
  listTrustedDevices,
  revokeAll as revokeAllTrusted,
  revokeById,
  revokeByToken,
  touchToken,
} from './trustStore.js';
import { getTunnelState, startTunnel, stopTunnel } from './tunnel.js';
import { ensureWinBridgeCompiled, inputBridge, screenBridge } from './winBridge.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PROJECT_ROOT = path.resolve(__dirname, '..');
const DIST_DIR = path.join(PROJECT_ROOT, 'dist');
const PORT = Number(process.env.PORT || 3847);
const COOKIE_NAME = 'remote_device_token';

const QUALITY_PRESETS = {
  fast: { quality: 35, maxWidth: 560 },
  bal: { quality: 46, maxWidth: 760 },
  hd: { quality: 62, maxWidth: 1024 },
};

function generatePin() {
  return String(crypto.randomInt(100000, 999999));
}

function isLoopbackAddress(addr = '') {
  return (
    addr === '127.0.0.1' ||
    addr === '::1' ||
    addr === '::ffff:127.0.0.1' ||
    addr.startsWith('127.')
  );
}

function extractHostName(hostHeader = '') {
  const raw = String(hostHeader).trim().toLowerCase();
  if (!raw) return '';
  if (raw.startsWith('[')) {
    const end = raw.indexOf(']');
    return end !== -1 ? raw.slice(0, end + 1) : raw;
  }
  return raw.split(':')[0];
}

function isDirectLocalhostRequest(req) {
  const remoteAddr = req.socket?.remoteAddress || '';
  if (!isLoopbackAddress(remoteAddr)) return false;

  const h = req.headers || {};
  if (
    h['cf-connecting-ip'] ||
    h['cf-ray'] ||
    h['x-forwarded-for'] ||
    h['x-forwarded-host']
  ) {
    return false;
  }

  const hostName = extractHostName(h.host || '');
  return (
    hostName === 'localhost' ||
    hostName === '127.0.0.1' ||
    hostName === '[::1]' ||
    hostName === '::1'
  );
}

function getClientIp(req) {
  const h = req.headers || {};
  const cfIp = typeof h['cf-connecting-ip'] === 'string' ? h['cf-connecting-ip'].trim() : '';
  if (cfIp) return cfIp;

  const xff = typeof h['x-forwarded-for'] === 'string' ? h['x-forwarded-for'] : '';
  if (xff) {
    const first = xff.split(',')[0].trim();
    if (first) return first;
  }

  return (req.socket?.remoteAddress || '').replace('::ffff:', '');
}

function parseCookies(cookieHeader = '') {
  const result = {};
  if (!cookieHeader || typeof cookieHeader !== 'string') return result;
  for (const part of cookieHeader.split(';')) {
    const eq = part.indexOf('=');
    if (eq === -1) continue;
    const key = part.slice(0, eq).trim();
    const val = part.slice(eq + 1).trim();
    if (key) {
      try {
        result[key] = decodeURIComponent(val);
      } catch {
        result[key] = val;
      }
    }
  }
  return result;
}

const state = {
  pin: generatePin(),
  sessionId: crypto.randomUUID(),
  approvalMode: 'auto_pin', // 'auto_pin' | 'manual'
  isAdmin: false,
  permissions: {
    screen: true,
    input: true,
  },
  hostWs: null,
  hostStreamWs: null,
  hostStreaming: false,
  lastNativeFrame: null, // Buffer | null
  lastHostFrame: null, // Buffer | null
  lastRelayDemand: false,
  remotes: new Map(), // clientId -> { id, ws, streamWs, streamKey, inFlight, lastFrameSentAt, rttMs, deviceName, ip, approved, connectedAt, nativeStreaming, rtcReady, quality, trustedId, deviceToken }
  pendingApprovals: new Map(), // clientId -> { id, deviceName, ip, requestedAt }
  auditLog: [],
};

function addAudit(source, action, detail, allowed = true) {
  const entry = {
    id: crypto.randomUUID(),
    ts: new Date().toISOString(),
    source,
    action,
    detail: typeof detail === 'string' ? detail : JSON.stringify(detail || {}),
    allowed,
  };
  state.auditLog.unshift(entry);
  if (state.auditLog.length > 100) state.auditLog.length = 100;
  sendToHost({ type: 'audit_entry', entry });
}

function sendJson(ws, payload) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(payload));
  }
}

function sendToHost(payload) {
  sendJson(state.hostWs, payload);
}

function broadcastApprovedRemotes(payload) {
  for (const remote of state.remotes.values()) {
    if (remote.approved) sendJson(remote.ws, payload);
  }
}

function computeHostRelayNeeded() {
  if (!state.hostStreaming || !state.permissions.screen) return false;
  for (const remote of state.remotes.values()) {
    if (
      remote.approved &&
      remote.nativeStreaming &&
      !remote.rtcReady &&
      remote.ws.readyState === WebSocket.OPEN
    ) {
      return true;
    }
  }
  return false;
}

function notifyRelayDemand(force = false) {
  const active = computeHostRelayNeeded();
  if (force || active !== state.lastRelayDemand) {
    state.lastRelayDemand = active;
    sendToHost({ type: 'relay_demand', active });
  }
}

function handleTunnelChange(tunnel) {
  sendToHost({ type: 'tunnel_state', tunnel });
  if (tunnel.status === 'online' && tunnel.publicUrl) {
    const publicUrl = `${tunnel.publicUrl}/?mode=remote&pin=${state.pin}`;
    addAudit('TUNNEL', 'TUNNEL_ONLINE', tunnel.publicUrl, true);
    console.log('----------------------------------------------------');
    console.log(`  INTERNET TUNNEL : ${tunnel.publicUrl}`);
    console.log(`  DIRECT PHONE URL: ${publicUrl}`);
    console.log('----------------------------------------------------');
  } else if (tunnel.status === 'off') {
    addAudit('TUNNEL', 'TUNNEL_OFF', 'Tunnel stopped', true);
  } else if (tunnel.status === 'error' && tunnel.error) {
    addAudit('TUNNEL', 'TUNNEL_ERROR', tunnel.error, false);
  }
}

function getHostSnapshot() {
  return {
    pin: state.pin,
    sessionId: state.sessionId,
    approvalMode: state.approvalMode,
    isAdmin: state.isAdmin,
    permissions: state.permissions,
    hostStreaming: state.hostStreaming,
    remotes: Array.from(state.remotes.values())
      .filter((r) => r.approved)
      .map((r) => ({
        id: r.id,
        deviceName: r.deviceName,
        ip: r.ip,
        connectedAt: r.connectedAt,
      })),
    trustedDevices: listTrustedDevices(),
    pendingApprovals: Array.from(state.pendingApprovals.values()),
    auditLog: state.auditLog,
  };
}

function syncHostState() {
  sendToHost({ type: 'host_state', state: getHostSnapshot() });
}

function syncPermissionsToRemotes() {
  broadcastApprovedRemotes({
    type: 'permissions_update',
    permissions: state.permissions,
    hostStreaming: state.hostStreaming,
  });
}

function closeRemoteRecord(remote, code = 4001, reason = 'Closed') {
  try {
    remote.ws?.close(code, reason);
  } catch {}
  try {
    remote.streamWs?.close(code, reason);
  } catch {}
}

function revokeAllRemotes(reason = 'Revoked by Host') {
  for (const remote of state.remotes.values()) {
    sendJson(remote.ws, { type: 'revoked', reason });
    closeRemoteRecord(remote, 4001, reason);
  }
  state.remotes.clear();
  state.pendingApprovals.clear();
  state.hostStreaming = false;
  state.lastHostFrame = null;
  revokeAllTrusted();
  sendToHost({ type: 'rtc_stop_all' });
  notifyRelayDemand(true);
  addAudit('HOST', 'REVOKE_ALL', reason, true);
  syncHostState();
}

// End-to-end FRAME_ACK credit flow control on /ws-stream
function canSendFrame(remote) {
  if (!remote.approved || !remote.nativeStreaming || remote.rtcReady) return false;
  if (!remote.streamWs || remote.streamWs.readyState !== WebSocket.OPEN) return false;
  if (remote.streamWs.bufferedAmount >= 24_000) return false;

  if (remote.inFlight > 0 && Date.now() - remote.lastFrameSentAt > 1500) {
    remote.inFlight = 0;
  }

  const maxInFlight = remote.rttMs > 50 ? 1 : 2;
  return remote.inFlight < maxInFlight;
}

function sendFrameToRemote(remote, buf) {
  if (!remote.streamWs || remote.streamWs.readyState !== WebSocket.OPEN) return false;
  remote.streamWs.send(buf, { binary: true });
  remote.inFlight += 1;
  remote.lastFrameSentAt = Date.now();
  return true;
}

// Adaptive binary JPEG native screen stream loop on /ws-stream
let nativeStreamTimeout = null;
let nativeLoopRunning = false;
let nativeGrabBusy = false;

function resolveCycleQuality(subscribers) {
  if (subscribers.some((s) => s.quality === 'fast')) return QUALITY_PRESETS.fast;
  if (subscribers.some((s) => s.quality === 'bal')) return QUALITY_PRESETS.bal;
  return QUALITY_PRESETS.hd;
}

async function runNativeStreamCycle() {
  if (nativeGrabBusy) return;

  const activeSubscribers = Array.from(state.remotes.values()).filter(
    (r) =>
      r.approved &&
      r.nativeStreaming &&
      !r.rtcReady &&
      r.streamWs &&
      r.streamWs.readyState === WebSocket.OPEN
  );
  if (activeSubscribers.length === 0) {
    nativeLoopRunning = false;
    nativeStreamTimeout = null;
    return;
  }

  // If Host Chrome WebP relay is actively pushing frames, pause duplicate GDI captures
  if (state.hostStreaming && state.lastHostFrame) {
    nativeStreamTimeout = setTimeout(runNativeStreamCycle, 120);
    return;
  }

  const readySubs = activeSubscribers.filter(canSendFrame);
  if (readySubs.length === 0) {
    // All clients still decoding/receiving their in-flight frame; wake up when ack arrives or watchdog polls
    nativeStreamTimeout = setTimeout(runNativeStreamCycle, 45);
    return;
  }

  const startMs = Date.now();
  if (state.permissions.screen) {
    nativeGrabBusy = true;
    try {
      const preset = resolveCycleQuality(readySubs);
      const frame = await screenBridge.screenGrab(preset.quality, preset.maxWidth, false);
      if (frame && !frame.unchanged && frame.base64) {
        const jpegBuffer = Buffer.from(frame.base64, 'base64');
        state.lastNativeFrame = jpegBuffer;
        for (const sub of readySubs) {
          if (canSendFrame(sub)) {
            sendFrameToRemote(sub, jpegBuffer);
          }
        }
      }
    } catch {
      // Ignore transient capture error
    } finally {
      nativeGrabBusy = false;
    }
  }

  const elapsed = Date.now() - startMs;
  const delay = Math.max(8, 38 - elapsed);
  nativeStreamTimeout = setTimeout(runNativeStreamCycle, delay);
}

function kickNativeStreamLoop() {
  if (!nativeLoopRunning) {
    nativeLoopRunning = true;
    nativeStreamTimeout = setTimeout(runNativeStreamCycle, 0);
    return;
  }
  if (!nativeGrabBusy && nativeStreamTimeout) {
    clearTimeout(nativeStreamTimeout);
    nativeStreamTimeout = setTimeout(runNativeStreamCycle, 0);
  }
}

// Coalesced relative mouse mover so burst gestures never stall or queue behind each other
let pendingMoveDx = 0;
let pendingMoveDy = 0;
let moveFlushActive = false;

async function flushPendingMouseMove() {
  if (moveFlushActive) return;
  moveFlushActive = true;
  try {
    while (pendingMoveDx !== 0 || pendingMoveDy !== 0) {
      const dx = Math.round(pendingMoveDx);
      const dy = Math.round(pendingMoveDy);
      pendingMoveDx -= dx;
      pendingMoveDy -= dy;
      if (dx !== 0 || dy !== 0) {
        await inputBridge.mouseMoveRel(dx, dy);
      } else {
        break;
      }
    }
  } catch {
    pendingMoveDx = 0;
    pendingMoveDy = 0;
  } finally {
    moveFlushActive = false;
  }
}

const app = express();
app.use(express.json());

app.post('/api/auth/set-cookie', (req, res) => {
  const token = typeof req.body?.token === 'string' ? req.body.token.trim() : '';
  const trusted = findByToken(token);
  if (!trusted) {
    return res.status(401).json({ ok: false, error: 'Invalid device token' });
  }
  const isHttps =
    req.headers['x-forwarded-proto'] === 'https' || req.socket?.encrypted;
  const parts = [
    `${COOKIE_NAME}=${encodeURIComponent(token)}`,
    'Path=/',
    'Max-Age=2592000',
    'HttpOnly',
    'SameSite=Lax',
  ];
  if (isHttps) parts.push('Secure');
  res.setHeader('Set-Cookie', parts.join('; '));
  return res.json({ ok: true, id: trusted.id });
});

app.post('/api/auth/logout', (req, res) => {
  const cookies = parseCookies(req.headers.cookie || '');
  const token =
    cookies[COOKIE_NAME] ||
    (typeof req.body?.token === 'string' ? req.body.token.trim() : '');
  if (token) {
    const removed = revokeByToken(token);
    if (removed) {
      addAudit(removed.deviceName, 'LOGOUT', 'Cookie & trust revoked', true);
      syncHostState();
    }
  }
  const isHttps =
    req.headers['x-forwarded-proto'] === 'https' || req.socket?.encrypted;
  const parts = [
    `${COOKIE_NAME}=`,
    'Path=/',
    'Max-Age=0',
    'HttpOnly',
    'SameSite=Lax',
  ];
  if (isHttps) parts.push('Secure');
  res.setHeader('Set-Cookie', parts.join('; '));
  return res.json({ ok: true });
});

app.get('/api/info', async (req, res) => {
  const isLocal = isDirectLocalhostRequest(req);
  const net = getLanInterfaces();
  const requestedIp =
    typeof req.query.ip === 'string' &&
    net.candidates.some((c) => c.address === req.query.ip)
      ? req.query.ip
      : net.primaryIp;

  const basePayload = {
    ok: true,
    port: PORT,
    primaryIp: requestedIp,
    interfaces: net.candidates,
    isLocalhost: isLocal,
    approvalMode: state.approvalMode,
    permissions: state.permissions,
  };

  if (isLocal) {
    const connectUrl = `http://${requestedIp}:${PORT}/?mode=remote&pin=${state.pin}`;
    const qrDataUrl = await QRCode.toDataURL(connectUrl, {
      margin: 2,
      width: 320,
      color: { dark: '#0A0A0A', light: '#F3F3EE' },
    });

    const tunnel = getTunnelState();
    const publicConnectUrl = tunnel.publicUrl
      ? `${tunnel.publicUrl}/?mode=remote&pin=${state.pin}`
      : null;
    const publicQrDataUrl = publicConnectUrl
      ? await QRCode.toDataURL(publicConnectUrl, {
          margin: 2,
          width: 320,
          color: { dark: '#0A0A0A', light: '#F3F3EE' },
        })
      : null;

    return res.json({
      ...basePayload,
      pin: state.pin,
      connectUrl,
      qrDataUrl,
      tunnel,
      publicConnectUrl,
      publicQrDataUrl,
    });
  }

  return res.json(basePayload);
});

app.post('/api/host/rotate-pin', (req, res) => {
  if (!isDirectLocalhostRequest(req)) {
    return res.status(403).json({ error: 'Host-only endpoint' });
  }
  state.pin = generatePin();
  revokeAllRemotes('PIN rotated by Host');
  return res.json({ ok: true, pin: state.pin });
});

if (fs.existsSync(DIST_DIR)) {
  app.use(express.static(DIST_DIR));
  app.use((_req, res) => {
    res.sendFile(path.join(DIST_DIR, 'index.html'));
  });
} else {
  app.get('/', (_req, res) => {
    res.send('REMOTE.LAPTOP server running. Build UI with `npm run build` or run Vite dev server.');
  });
}

const server = http.createServer(app);
const wssControl = new WebSocketServer({ noServer: true });
const wssStream = new WebSocketServer({ noServer: true });

server.on('upgrade', (req, socket, head) => {
  try {
    const parsed = new URL(req.url || '/', 'http://localhost');
    if (parsed.pathname === '/ws') {
      wssControl.handleUpgrade(req, socket, head, (ws) => {
        wssControl.emit('connection', ws, req);
      });
    } else if (parsed.pathname === '/ws-stream') {
      wssStream.handleUpgrade(req, socket, head, (ws) => {
        wssStream.emit('connection', ws, req, parsed);
      });
    } else {
      socket.destroy();
    }
  } catch {
    socket.destroy();
  }
});

function requirePermission(remote, category, actionName) {
  if (!state.permissions[category]) {
    addAudit(remote.deviceName, actionName, `Blocked (${category} disabled)`, false);
    sendJson(remote.ws, {
      type: 'error',
      code: 'PERMISSION_DENIED',
      category,
      message: `Access to ${category.toUpperCase()} is disabled by Host`,
    });
    return false;
  }
  return true;
}

// --- DEDICATED VIDEO STREAM SOCKET (/ws-stream) ---
wssStream.on('connection', async (ws, req, parsedUrl) => {
  const roleParam = parsedUrl.searchParams.get('role');

  if (roleParam === 'host') {
    if (!isDirectLocalhostRequest(req)) {
      ws.close(4003, 'Forbidden');
      return;
    }
    if (state.hostStreamWs && state.hostStreamWs !== ws) {
      try {
        state.hostStreamWs.close(4000, 'Replaced');
      } catch {}
    }
    state.hostStreamWs = ws;

    ws.on('message', (raw, isBinary) => {
      if (!isBinary || !state.hostStreaming || !state.permissions.screen) return;
      const frameBuf = Buffer.isBuffer(raw) ? raw : Buffer.from(raw);
      state.lastHostFrame = frameBuf;
      for (const remote of state.remotes.values()) {
        if (canSendFrame(remote)) {
          sendFrameToRemote(remote, frameBuf);
        }
      }
    });

    ws.on('close', () => {
      if (state.hostStreamWs === ws) {
        state.hostStreamWs = null;
      }
    });
    return;
  }

  if (roleParam === 'remote') {
    const clientId = parsedUrl.searchParams.get('clientId') || '';
    const key = parsedUrl.searchParams.get('key') || '';
    const remote = state.remotes.get(clientId);

    if (!remote || !remote.approved || !remote.streamKey || remote.streamKey !== key) {
      ws.close(4003, 'Unauthorized stream');
      return;
    }

    if (remote.streamWs && remote.streamWs !== ws) {
      try {
        remote.streamWs.close(4000, 'Replaced');
      } catch {}
    }
    remote.streamWs = ws;
    remote.inFlight = 0;

    ws.on('message', (raw, isBinary) => {
      if (isBinary) {
        remote.inFlight = Math.max(0, remote.inFlight - 1);
        kickNativeStreamLoop();
        return;
      }
      try {
        const msg = JSON.parse(raw.toString());
        if (msg.type === 'ack') {
          remote.inFlight = Math.max(0, remote.inFlight - 1);
          if (typeof msg.rtt === 'number' && msg.rtt > 0) {
            remote.rttMs = msg.rtt;
          }
          kickNativeStreamLoop();
        }
      } catch {}
    });

    ws.on('close', () => {
      if (remote.streamWs === ws) {
        remote.streamWs = null;
        remote.inFlight = 0;
      }
    });

    // Push instant initial frame if remote already wants stream
    if (remote.nativeStreaming && state.permissions.screen && !remote.rtcReady) {
      let instantFrame = state.hostStreaming
        ? state.lastHostFrame || state.lastNativeFrame
        : state.lastNativeFrame;
      if (!instantFrame) {
        try {
          const preset = QUALITY_PRESETS[remote.quality] || QUALITY_PRESETS.bal;
          const grabbed = await screenBridge.screenGrab(preset.quality, preset.maxWidth, true);
          if (grabbed?.base64) {
            instantFrame = Buffer.from(grabbed.base64, 'base64');
            state.lastNativeFrame = instantFrame;
          }
        } catch {}
      }
      if (instantFrame && canSendFrame(remote)) {
        sendFrameToRemote(remote, instantFrame);
      }
      kickNativeStreamLoop();
    }
    return;
  }

  ws.close(4000, 'Invalid stream role');
});

// --- DEDICATED CONTROL SOCKET (/ws) — 100% free of video frames ---
wssControl.on('connection', (ws, req) => {
  const clientIp = getClientIp(req);
  const isDirectLocal = isDirectLocalhostRequest(req);
  const handshakeCookies = parseCookies(req.headers?.cookie || '');
  const clientId = crypto.randomUUID();
  let role = null; // 'host' | 'remote'

  ws.on('message', async (raw) => {
    let msg;
    try {
      msg = JSON.parse(raw.toString());
    } catch {
      return;
    }

    if (msg.type === 'ping') {
      if (role === 'remote' && typeof msg.lastRtt === 'number') {
        const r = state.remotes.get(clientId);
        if (r) r.rttMs = msg.lastRtt;
      }
      sendJson(ws, { type: 'pong', t: msg.t });
      return;
    }

    // Host registration (direct localhost only)
    if (msg.type === 'register_host') {
      if (!isDirectLocal) {
        sendJson(ws, { type: 'error', message: 'Host role restricted to direct localhost' });
        ws.close(4003, 'Forbidden');
        return;
      }
      role = 'host';
      state.hostWs = ws;
      addAudit('HOST', 'HOST_ONLINE', 'Chrome Host Console connected', true);
      syncHostState();
      sendToHost({ type: 'tunnel_state', tunnel: getTunnelState() });
      notifyRelayDemand(true);
      return;
    }

    // Host commands
    if (role === 'host') {
      switch (msg.type) {
        case 'set_permissions':
          state.permissions = {
            screen: Boolean(msg.permissions?.screen),
            input: Boolean(msg.permissions?.input),
          };
          addAudit('HOST', 'PERMISSIONS', state.permissions, true);
          syncPermissionsToRemotes();
          syncHostState();
          notifyRelayDemand();
          break;

        case 'set_approval_mode':
          state.approvalMode = msg.mode === 'manual' ? 'manual' : 'auto_pin';
          addAudit('HOST', 'APPROVAL_MODE', state.approvalMode, true);
          syncHostState();
          break;

        case 'host_stream_state':
          state.hostStreaming = Boolean(msg.streaming);
          if (!state.hostStreaming) {
            state.lastHostFrame = null;
          }
          broadcastApprovedRemotes({
            type: 'host_stream_state',
            streaming: state.hostStreaming,
          });
          syncHostState();
          notifyRelayDemand(true);
          break;

        case 'host_tunnel_start':
          startTunnel(PORT, handleTunnelChange);
          break;

        case 'host_tunnel_stop':
          stopTunnel(handleTunnelChange);
          break;

        case 'approve_client': {
          const target = state.remotes.get(msg.clientId);
          state.pendingApprovals.delete(msg.clientId);
          if (target) {
            if (msg.allow) {
              target.approved = true;
              const trusted = createTrustedDevice(target.deviceName, target.ip);
              target.trustedId = trusted.id;
              target.deviceToken = trusted.token;
              sendJson(target.ws, {
                type: 'auth_ok',
                clientId: target.id,
                streamKey: target.streamKey,
                deviceToken: trusted.token,
                permissions: state.permissions,
                hostStreaming: state.hostStreaming,
              });
              addAudit('HOST', 'CLIENT_APPROVED', target.deviceName, true);
              notifyRelayDemand();
            } else {
              sendJson(target.ws, { type: 'auth_denied', reason: 'Denied by Host' });
              closeRemoteRecord(target, 4002, 'Denied');
              state.remotes.delete(msg.clientId);
              addAudit('HOST', 'CLIENT_DENIED', target.deviceName, false);
            }
          }
          syncHostState();
          break;
        }

        case 'kick_client': {
          const target = state.remotes.get(msg.clientId);
          if (target) {
            sendJson(target.ws, { type: 'revoked', reason: 'Disconnected by Host' });
            closeRemoteRecord(target, 4001, 'Kicked');
            state.remotes.delete(msg.clientId);
            addAudit('HOST', 'KICK_CLIENT', target.deviceName, true);
            syncHostState();
            notifyRelayDemand();
          }
          break;
        }

        case 'revoke_trusted_device': {
          const removed = revokeById(msg.id);
          if (removed) {
            for (const [cid, rem] of state.remotes.entries()) {
              if (rem.trustedId === removed.id || rem.deviceToken === removed.token) {
                sendJson(rem.ws, { type: 'revoked', reason: 'Device trust revoked by Host' });
                closeRemoteRecord(rem, 4001, 'Revoked');
                state.remotes.delete(cid);
              }
            }
            addAudit('HOST', 'TRUST_REVOKED', removed.deviceName, true);
            syncHostState();
            notifyRelayDemand();
          }
          break;
        }

        case 'revoke_all':
          revokeAllRemotes('Panic revoke from Host Console');
          break;

        case 'rtc_offer':
        case 'rtc_ice': {
          const target = state.remotes.get(msg.targetId);
          if (target && target.approved) {
            sendJson(target.ws, { ...msg, fromId: 'host' });
          }
          break;
        }
      }
      return;
    }

    // Automatic zero-PIN cookie / trusted-token reconnect
    if (msg.type === 'auth_auto') {
      role = 'remote';
      const candidateToken =
        handshakeCookies[COOKIE_NAME] ||
        (typeof msg.token === 'string' ? msg.token.trim() : '');
      const trusted = touchToken(candidateToken, clientIp);
      if (!trusted) {
        sendJson(ws, { type: 'auth_auto_failed' });
        return;
      }

      const streamKey = crypto.randomBytes(16).toString('hex');
      const clientRecord = {
        id: clientId,
        ws,
        streamWs: null,
        streamKey,
        inFlight: 0,
        lastFrameSentAt: 0,
        rttMs: 30,
        deviceName: trusted.deviceName,
        ip: clientIp,
        approved: true,
        connectedAt: new Date().toISOString(),
        nativeStreaming: false,
        rtcReady: false,
        quality: 'bal',
        trustedId: trusted.id,
        deviceToken: trusted.token,
      };
      state.remotes.set(clientId, clientRecord);
      sendJson(ws, {
        type: 'auth_ok',
        clientId,
        streamKey,
        trusted: true,
        deviceToken: trusted.token,
        permissions: state.permissions,
        hostStreaming: state.hostStreaming,
      });
      addAudit(trusted.deviceName, 'AUTO_COOKIE', `Resumed (${clientIp})`, true);
      syncHostState();
      return;
    }

    // Remote PIN authentication
    if (msg.type === 'auth') {
      role = 'remote';
      const pin = String(msg.pin || '').trim();
      const deviceName = String(msg.deviceName || 'PHONE').slice(0, 32);

      if (pin !== state.pin) {
        addAudit(deviceName, 'AUTH_FAIL', `Invalid PIN from ${clientIp}`, false);
        sendJson(ws, { type: 'auth_denied', reason: 'Invalid pairing PIN' });
        return;
      }

      const approved = state.approvalMode === 'auto_pin';
      const streamKey = crypto.randomBytes(16).toString('hex');
      const clientRecord = {
        id: clientId,
        ws,
        streamWs: null,
        streamKey,
        inFlight: 0,
        lastFrameSentAt: 0,
        rttMs: 30,
        deviceName,
        ip: clientIp,
        approved,
        connectedAt: new Date().toISOString(),
        nativeStreaming: false,
        rtcReady: false,
        quality: 'bal',
        trustedId: null,
        deviceToken: null,
      };
      state.remotes.set(clientId, clientRecord);

      if (approved) {
        const trusted = createTrustedDevice(deviceName, clientIp);
        clientRecord.trustedId = trusted.id;
        clientRecord.deviceToken = trusted.token;
        sendJson(ws, {
          type: 'auth_ok',
          clientId,
          streamKey,
          deviceToken: trusted.token,
          permissions: state.permissions,
          hostStreaming: state.hostStreaming,
        });
        addAudit(deviceName, 'PAIRED', `Trusted cookie issued (${clientIp})`, true);
      } else {
        state.pendingApprovals.set(clientId, {
          id: clientId,
          deviceName,
          ip: clientIp,
          requestedAt: new Date().toISOString(),
        });
        sendJson(ws, { type: 'auth_pending' });
        addAudit(deviceName, 'PAIR_REQUEST', 'Waiting for Host approval', true);
      }
      syncHostState();
      return;
    }

    const remote = state.remotes.get(clientId);
    if (role !== 'remote' || !remote || !remote.approved) {
      sendJson(ws, { type: 'error', message: 'Not paired or awaiting approval' });
      return;
    }

    try {
      switch (msg.type) {
        case 'logout': {
          const tok = remote.deviceToken || handshakeCookies[COOKIE_NAME];
          if (tok) revokeByToken(tok);
          state.remotes.delete(clientId);
          addAudit(remote.deviceName, 'LOGOUT', 'User logged out', true);
          syncHostState();
          notifyRelayDemand();
          closeRemoteRecord(remote, 4000, 'Logged out');
          break;
        }

        // WebRTC signaling
        case 'rtc_request_stream':
          if (!requirePermission(remote, 'screen', 'STREAM_REQUEST')) return;
          sendToHost({ type: 'rtc_request_stream', clientId });
          break;

        case 'rtc_answer':
        case 'rtc_ice':
          sendToHost({ ...msg, fromId: clientId });
          break;

        case 'rtc_ready':
          remote.rtcReady = Boolean(msg.ready);
          notifyRelayDemand();
          break;

        case 'stream_quality': {
          const q = msg.quality;
          if (q === 'fast' || q === 'bal' || q === 'hd') {
            remote.quality = q;
            sendToHost({ type: 'relay_quality', quality: q });
          }
          break;
        }

        case 'native_stream_start': {
          if (!requirePermission(remote, 'screen', 'NATIVE_STREAM')) return;
          remote.nativeStreaming = true;
          notifyRelayDemand();

          if (remote.streamWs && remote.streamWs.readyState === WebSocket.OPEN && canSendFrame(remote)) {
            let instantFrame = state.hostStreaming
              ? state.lastHostFrame || state.lastNativeFrame
              : state.lastNativeFrame;
            if (!instantFrame) {
              try {
                const preset = QUALITY_PRESETS[remote.quality] || QUALITY_PRESETS.bal;
                const grabbed = await screenBridge.screenGrab(preset.quality, preset.maxWidth, true);
                if (grabbed?.base64) {
                  instantFrame = Buffer.from(grabbed.base64, 'base64');
                  state.lastNativeFrame = instantFrame;
                }
              } catch {}
            }
            if (instantFrame) sendFrameToRemote(remote, instantFrame);
          }

          kickNativeStreamLoop();
          addAudit(remote.deviceName, 'NATIVE_STREAM_ON', `Stream active (${remote.quality})`, true);
          break;
        }

        case 'native_stream_stop':
          remote.nativeStreaming = false;
          notifyRelayDemand();
          break;

        // Input controls (non-blocking coalesced move + dedicated inputBridge)
        case 'mouse_move_rel':
          if (!requirePermission(remote, 'input', 'MOUSE_REL')) return;
          pendingMoveDx += Number(msg.dx) || 0;
          pendingMoveDy += Number(msg.dy) || 0;
          void flushPendingMouseMove();
          break;

        case 'mouse_move_abs':
          if (!requirePermission(remote, 'input', 'MOUSE_ABS')) return;
          await inputBridge.mouseMoveAbs(msg.nx ?? 0.5, msg.ny ?? 0.5);
          break;

        case 'mouse_click':
          if (!requirePermission(remote, 'input', 'MOUSE_CLICK')) return;
          if (typeof msg.nx === 'number' && typeof msg.ny === 'number') {
            await inputBridge.mouseMoveAbs(msg.nx, msg.ny);
          }
          await inputBridge.mouseClick(msg.button || 'left', msg.action || 'click');
          addAudit(remote.deviceName, 'CLICK', `${msg.button || 'left'}:${msg.action || 'click'}`, true);
          break;

        case 'mouse_scroll':
          if (!requirePermission(remote, 'input', 'SCROLL')) return;
          void inputBridge.mouseScroll(msg.dx || 0, msg.dy || 0);
          break;

        case 'key_text':
          if (!requirePermission(remote, 'input', 'KEY_TEXT')) return;
          await inputBridge.keyText(String(msg.text || ''));
          addAudit(remote.deviceName, 'TYPE', `${String(msg.text || '').length} chars`, true);
          break;

        case 'key_combo':
          if (!requirePermission(remote, 'input', 'KEY_COMBO')) return;
          await inputBridge.keyCombo(Array.isArray(msg.keys) ? msg.keys : []);
          addAudit(remote.deviceName, 'HOTKEY', (msg.keys || []).join('+'), true);
          break;

        case 'clipboard_set':
          if (!requirePermission(remote, 'input', 'CLIPBOARD_SET')) return;
          await inputBridge.clipboardSet(String(msg.text || ''));
          addAudit(remote.deviceName, 'CLIPBOARD_PUSH', `${String(msg.text || '').length} chars`, true);
          sendJson(ws, { type: 'toast', message: 'Clipboard sent to laptop' });
          break;

        case 'clipboard_get': {
          if (!requirePermission(remote, 'input', 'CLIPBOARD_GET')) return;
          const text = await inputBridge.clipboardGet();
          sendJson(ws, { type: 'clipboard_value', text: text || '' });
          addAudit(remote.deviceName, 'CLIPBOARD_PULL', `${String(text || '').length} chars`, true);
          break;
        }
      }
    } catch (err) {
      sendJson(ws, { type: 'error', message: err.message });
    }
  });

  ws.on('close', () => {
    if (role === 'host' && state.hostWs === ws) {
      state.hostWs = null;
      state.hostStreaming = false;
      state.lastHostFrame = null;
      try { state.hostStreamWs?.close(4000, 'Host closed'); } catch {}
      state.hostStreamWs = null;
      broadcastApprovedRemotes({ type: 'host_stream_state', streaming: false });
      notifyRelayDemand(true);
      addAudit('HOST', 'HOST_OFFLINE', 'Chrome Host Console closed', true);
    } else if (role === 'remote') {
      const rem = state.remotes.get(clientId);
      if (rem) {
        try { rem.streamWs?.close(4000, 'Control closed'); } catch {}
      }
      state.remotes.delete(clientId);
      state.pendingApprovals.delete(clientId);
      if (rem) {
        addAudit(rem.deviceName, 'DISCONNECTED', rem.ip, true);
        syncHostState();
        notifyRelayDemand();
      }
    }
  });
});

async function start() {
  try {
    ensureWinBridgeCompiled();
    const [inPing] = await Promise.all([inputBridge.ping(), screenBridge.ping()]);
    state.isAdmin = Boolean(inPing?.isAdmin);
    console.log(
      `[REMOTE.LAPTOP] WinBridge input + screen workers ready (Admin: ${state.isAdmin ? 'YES' : 'NO'}).`
    );

    // Warm up GDI+ screen capture pipeline in background so first client gets instant frame
    screenBridge
      .screenGrab(46, 760, true)
      .then((frame) => {
        if (frame?.base64) {
          state.lastNativeFrame = Buffer.from(frame.base64, 'base64');
        }
      })
      .catch(() => {});
  } catch (err) {
    console.error('[REMOTE.LAPTOP] WinBridge startup warning:', err.message);
  }

  server.listen(PORT, '0.0.0.0', () => {
    const net = getLanInterfaces();
    console.log('====================================================');
    console.log(`  REMOTE.LAPTOP // SERVER ONLINE`);
    console.log(`  HOST CONSOLE : http://localhost:${PORT}/?mode=host`);
    console.log(`  MOBILE URL   : http://${net.primaryIp}:${PORT}/?mode=remote&pin=${state.pin}`);
    console.log(`  PAIRING PIN  : ${state.pin}`);
    console.log(`  ADMIN MODE   : ${state.isAdmin ? 'ELEVATED (TaskMgr OK)' : 'STANDARD USER'}`);
    console.log('====================================================');

    if (process.env.ENABLE_TUNNEL === '1' || process.argv.includes('--tunnel')) {
      startTunnel(PORT, handleTunnelChange);
    }
  });
}

start();
