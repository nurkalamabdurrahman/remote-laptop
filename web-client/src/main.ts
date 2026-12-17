import './style.css';
import { bootHostConsole } from './host';
import { KeyboardController } from './keyboard';
import {
  ACTION,
  MOUSE_BTN,
  decodeHostPacket,
  encodeMouseButton,
  encodeRttPing,
  encodeStreamConfig,
  encodeFrameAck,
} from './protocol';
import { ScreenRenderer } from './renderer';
import { TouchpadController } from './touchpad';

const TOKEN_KEY = 'remote_laptop_rust_token_v1';
const DEVICE_ID_KEY = 'remote_laptop_device_id_v1';
const THEME_KEY = 'remote_laptop_theme_v1';

type LayoutMode = 'split' | 'screen' | 'pad';
type QualityPreset = 'eco' | 'norm' | 'hd';

const PRESETS: Record<QualityPreset, { label: string; quality: number; fps: number }> = {
  eco: { label: 'ECO', quality: 34, fps: 24 },
  norm: { label: 'NORM', quality: 48, fps: 30 },
  hd: { label: 'HD', quality: 72, fps: 30 },
};

const app = document.getElementById('app')!;

function isTailscaleHost(host: string): boolean {
  return /^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(host);
}

function readInitialPreset(): QualityPreset {
  const modeParam = new URLSearchParams(window.location.search).get('mode');
  if (modeParam === 'eco' || modeParam === 'norm' || modeParam === 'hd') {
    return modeParam;
  }
  return isTailscaleHost(window.location.hostname) ? 'eco' : 'norm';
}

function getOrCreateDeviceId(): string {
  try {
    const existing = localStorage.getItem(DEVICE_ID_KEY);
    if (existing && /^[a-zA-Z0-9_-]{8,32}$/.test(existing)) return existing;
  } catch {}
  const bytes = new Uint8Array(8);
  if (typeof crypto !== 'undefined' && crypto.getRandomValues) {
    crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < 8; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  const id = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
  try {
    localStorage.setItem(DEVICE_ID_KEY, id);
  } catch {}
  return id;
}

function readCookieAuth(): string {
  try {
    const m = document.cookie.match(/(?:^|;\s*)rl_auth=([^;]+)/);
    return m ? decodeURIComponent(m[1]).trim() : '';
  } catch {
    return '';
  }
}

function readInitialSecret(): string {
  const params = new URLSearchParams(window.location.search);
  const urlSecret = (params.get('pin') || params.get('token') || '').trim();
  if (urlSecret) return urlSecret;
  try {
    const stored = localStorage.getItem(TOKEN_KEY) || '';
    if (stored) return stored;
  } catch {}
  return readCookieAuth();
}

function saveSecret(secret: string): void {
  try {
    if (secret) localStorage.setItem(TOKEN_KEY, secret);
    else localStorage.removeItem(TOKEN_KEY);
  } catch {}
}

function clearCookieAuth(): void {
  try {
    document.cookie = 'rl_auth=; Path=/; Max-Age=0; SameSite=Lax';
  } catch {}
}

function applySavedTheme(defaultTheme: 'light' | 'dark' = 'light'): 'light' | 'dark' {
  let theme: 'light' | 'dark' = defaultTheme;
  try {
    const saved = localStorage.getItem(THEME_KEY);
    if (saved === 'dark' || saved === 'light') theme = saved;
  } catch {}
  document.documentElement.setAttribute('data-theme', theme);
  return theme;
}

function detectDeviceLabel(): string {
  const ua = navigator.userAgent || '';
  if (/Android/i.test(ua)) return 'Android Chrome';
  if (/iPhone|iPad/i.test(ua)) return 'iPhone Browser';
  return 'Phone Chrome';
}

function formatTotalMb(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)}MB`;
}

function renderTokenGate(errorText = ''): void {
  applySavedTheme('dark');
  app.innerHTML = `
    <div class="auth-gate">
      <div style="border-bottom: var(--border); padding-bottom: 12px;">
        <div class="mono" style="font-size: 11px; color: var(--muted);">REMOTE.LAPTOP // PHONE GATE</div>
        <div style="font-size: 24px; font-weight: 700; letter-spacing: -0.04em;">SESSION PIN REQUIRED</div>
      </div>
      <div style="display: flex; flex-direction: column; gap: 10px;">
        <input id="token-input" class="input-raw" placeholder="Masukkan 6-Digit PIN atau scan QR dari PC..." />
        ${errorText ? `<div class="pill warn">${errorText}</div>` : ''}
      </div>
      <button id="token-submit" class="btn btn-invert" style="width: 100%; padding: 14px;">CONNECT TO LAPTOP</button>
    </div>
  `;

  const input = document.getElementById('token-input') as HTMLInputElement;
  const submit = () => {
    const t = input.value.trim();
    if (!t) return;
    saveSecret(t);
    bootRemote(t);
  };
  document.getElementById('token-submit')?.addEventListener('click', submit);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') submit();
  });
}

function bootRemote(secret: string): void {
  let activeSecret = secret;
  const deviceId = getOrCreateDeviceId();
  let triedStoredFallback = false;
  let theme = applySavedTheme('light');
  let layout: LayoutMode = 'split';
  let qualityMode: QualityPreset = readInitialPreset();
  let dragLocked = false;
  let ws: WebSocket | null = null;
  let lastRttMs = 20;
  let pingTimer: number | null = null;
  let reconnectTimer: number | null = null;
  let wakeLock: WakeLockSentinel | null = null;
  let loggedOut = false;
  let currentFps = 0;
  let rxBytesWindow = 0;
  let rxBytesTotal = 0;
  let rxKbps = 0;
  let reqId = '';
  let isConnecting = false;
  let connectGen = 0;
  let reconnectDelayMs = 1000;
  let hasRenderedFrame = false;
  const deviceLabel = detectDeviceLabel();

  app.innerHTML = `
    <div class="shell">
      <header class="topbar">
        <div class="topbar-left">
          <span class="pill warn" id="ws-status">CONN</span>
          <span class="pill-stat" id="telemetry-pill">0F·0K</span>
        </div>
        <div class="seg-group">
          <button class="btn btn-xs btn-invert" data-layout="split">SPLIT</button>
          <button class="btn btn-xs" data-layout="screen">SCR</button>
          <button class="btn btn-xs" data-layout="pad">PAD</button>
        </div>
        <div class="topbar-right">
          <button class="btn btn-xs ${qualityMode === 'eco' ? 'btn-active' : ''}" id="btn-quality">${PRESETS[qualityMode].label}</button>
          <button class="btn btn-xs" id="btn-menu" aria-label="Menu">≡</button>
        </div>
        <div class="menu-popover" id="menu-popover">
          <div class="menu-meta" id="menu-meta">0.0MB · 20MS</div>
          <div class="menu-row">
            <span class="mono" style="font-size: 11px; font-weight: 700;">SENS</span>
            <div style="display: inline-flex; align-items: center; gap: 6px;">
              <button class="btn btn-xs" id="sens-down">-</button>
              <span class="mono" style="font-size: 11px; font-weight: 700; min-width: 34px; text-align: center;" id="sens-label">1.6X</span>
              <button class="btn btn-xs" id="sens-up">+</button>
            </div>
          </div>
          <div class="menu-grid">
            <button class="btn btn-xs" id="btn-fs">FULLSCREEN</button>
            <button class="btn btn-xs" id="btn-theme">${theme === 'light' ? 'DARK' : 'PAPER'}</button>
          </div>
          <button class="btn btn-xs btn-accent" id="btn-logout" style="width: 100%;">LOGOUT</button>
        </div>
      </header>

      <main class="workspace mode-split" id="workspace">
        <section class="screen-pane" id="screen-pane">
          <canvas id="screen-canvas"></canvas>
          <div class="remote-cursor" id="remote-cursor"></div>
          <div class="screen-badge" id="screen-badge">MENGHUBUNGKAN KE LAPTOP...</div>
          <button class="zoom-pill" id="btn-zoom-reset">1.0X ×</button>
        </section>

        <section class="pad-pane">
          <div class="action-bar">
            <button class="btn action-btn" id="btn-lclk">L-CLK</button>
            <button class="btn action-btn" id="btn-drag">DRAG</button>
            <button class="btn action-btn" id="btn-rclk">R-CLK</button>
            <button class="btn action-btn btn-invert" id="btn-kb">KB</button>
          </div>
          <div class="touchpad-surface" id="touchpad-surface">
            <span class="pad-watermark">TRACKPAD</span>
            <span class="pad-watermark" id="pad-sens-hint">1.6X</span>
          </div>
        </section>
      </main>

      <section class="kb-dock" id="kb-dock"></section>
    </div>
  `;

  const statusPill = document.getElementById('ws-status')!;
  const telemetryPill = document.getElementById('telemetry-pill')!;
  const menuPopover = document.getElementById('menu-popover')!;
  const menuMeta = document.getElementById('menu-meta')!;
  const btnMenu = document.getElementById('btn-menu')!;
  const workspace = document.getElementById('workspace')!;
  const screenPane = document.getElementById('screen-pane')!;
  const screenBadge = document.getElementById('screen-badge')!;
  const btnZoomReset = document.getElementById('btn-zoom-reset')!;
  const canvas = document.getElementById('screen-canvas') as HTMLCanvasElement;
  const cursorEl = document.getElementById('remote-cursor');
  const padSurface = document.getElementById('touchpad-surface')!;
  const sensLabel = document.getElementById('sens-label')!;
  const padSensHint = document.getElementById('pad-sens-hint')!;
  const btnKb = document.getElementById('btn-kb')!;
  const btnDrag = document.getElementById('btn-drag')!;
  const btnQuality = document.getElementById('btn-quality')!;
  const btnTheme = document.getElementById('btn-theme')!;

  const sendBinary = (buf: ArrayBuffer) => {
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(buf);
    }
  };

  const isVideoPaused = () => layout === 'pad' || document.hidden;

  const updateTelemetryText = () => {
    if (isVideoPaused()) {
      telemetryPill.textContent = 'PAUSE';
    } else {
      telemetryPill.textContent = `${currentFps}F·${rxKbps}K`;
    }
    menuMeta.textContent = `${formatTotalMb(rxBytesTotal)} · ${lastRttMs}MS`;
  };

  const syncStreamState = () => {
    const preset = PRESETS[qualityMode];
    const targetFps = isVideoPaused() ? 0 : preset.fps;
    sendBinary(encodeStreamConfig(preset.quality, targetFps));
    updateTelemetryText();
  };

  const renderer = new ScreenRenderer(
    canvas,
    cursorEl,
    (fps) => {
      currentFps = fps;
      rxKbps = Math.round(rxBytesWindow / 1024);
      rxBytesWindow = 0;
      updateTelemetryText();
    },
    (zoom) => {
      if (zoom > 1.01) {
        btnZoomReset.textContent = `${zoom.toFixed(1)}X ×`;
        btnZoomReset.classList.add('visible');
      } else {
        btnZoomReset.classList.remove('visible');
      }
    }
  );

  const pad = new TouchpadController({
    surface: padSurface,
    screenPane,
    renderer,
    sendBinary,
    deltaEl: null,
    minMoveIntervalMs: isTailscaleHost(window.location.hostname) ? 25 : 16,
  });

  const keyboard = new KeyboardController({
    dock: document.getElementById('kb-dock')!,
    sendBinary,
    onToggleState: (open) => {
      btnKb.classList.toggle('btn-active', open);
    },
  });

  const closeMenu = () => {
    menuPopover.classList.remove('open');
    btnMenu.classList.remove('btn-invert');
  };

  btnMenu.addEventListener('click', (e) => {
    e.stopPropagation();
    const isOpen = menuPopover.classList.toggle('open');
    btnMenu.classList.toggle('btn-invert', isOpen);
  });

  const onDocPointerDown = (e: PointerEvent) => {
    const target = e.target as Node | null;
    if (menuPopover.classList.contains('open') && target && !menuPopover.contains(target) && target !== btnMenu) {
      closeMenu();
    }
  };
  document.addEventListener('pointerdown', onDocPointerDown);

  btnZoomReset.addEventListener('click', () => {
    renderer.setTransform(1, 0, 0);
  });

  document.querySelectorAll<HTMLButtonElement>('[data-layout]').forEach((btn) => {
    btn.addEventListener('click', () => {
      closeMenu();
      layout = (btn.dataset.layout as LayoutMode) || 'split';
      workspace.className = `workspace mode-${layout}`;
      document
        .querySelectorAll<HTMLButtonElement>('[data-layout]')
        .forEach((b) => b.classList.toggle('btn-invert', b === btn));
      syncStreamState();
    });
  });

  document.getElementById('btn-lclk')?.addEventListener('click', () => {
    sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
    sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
  });
  document.getElementById('btn-rclk')?.addEventListener('click', () => {
    sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.DOWN));
    sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.UP));
  });
  btnDrag.addEventListener('click', () => {
    dragLocked = !dragLocked;
    btnDrag.classList.toggle('btn-active', dragLocked);
    btnDrag.textContent = dragLocked ? 'DRAG*' : 'DRAG';
    sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, dragLocked ? ACTION.DOWN : ACTION.UP));
  });
  btnKb.addEventListener('click', () => {
    closeMenu();
    keyboard.toggleOpenAndFocus();
  });

  const syncSensLabels = (val: number) => {
    const text = `${val.toFixed(1)}X`;
    sensLabel.textContent = text;
    padSensHint.textContent = text;
  };
  document.getElementById('sens-down')?.addEventListener('click', () => {
    syncSensLabels(pad.adjustSensitivity(-0.2));
  });
  document.getElementById('sens-up')?.addEventListener('click', () => {
    syncSensLabels(pad.adjustSensitivity(0.2));
  });

  btnQuality.addEventListener('click', () => {
    closeMenu();
    qualityMode = qualityMode === 'eco' ? 'norm' : qualityMode === 'norm' ? 'hd' : 'eco';
    btnQuality.textContent = PRESETS[qualityMode].label;
    btnQuality.classList.toggle('btn-active', qualityMode === 'eco');
    syncStreamState();
  });

  document.getElementById('btn-fs')?.addEventListener('click', async () => {
    closeMenu();
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else await document.documentElement.requestFullscreen();
    } catch {}
  });

  btnTheme.addEventListener('click', () => {
    theme = theme === 'light' ? 'dark' : 'light';
    document.documentElement.setAttribute('data-theme', theme);
    try {
      localStorage.setItem(THEME_KEY, theme);
    } catch {}
    btnTheme.textContent = theme === 'light' ? 'DARK' : 'PAPER';
  });

  const acquireWakeLock = async () => {
    if (!('wakeLock' in navigator) || document.visibilityState !== 'visible') return;
    try {
      wakeLock = await navigator.wakeLock.request('screen');
    } catch {}
  };
  const reconnectImmediately = () => {
    if (loggedOut || document.hidden || isConnecting) return;
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
    void connect();
  };
  const onVisibilityChange = () => {
    if (loggedOut) return;
    if (document.visibilityState === 'visible') {
      void acquireWakeLock();
      reconnectImmediately();
    }
    syncStreamState();
  };
  const onPageShow = (ev: PageTransitionEvent) => {
    if (ev.persisted || !isConnecting) reconnectImmediately();
  };
  const onOnline = () => reconnectImmediately();
  void acquireWakeLock();
  document.addEventListener('visibilitychange', onVisibilityChange);
  window.addEventListener('pageshow', onPageShow);
  window.addEventListener('online', onOnline);

  const cleanup = () => {
    loggedOut = true;
    connectGen++;
    isConnecting = false;
    if (pingTimer) {
      clearInterval(pingTimer);
      pingTimer = null;
    }
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    document.removeEventListener('visibilitychange', onVisibilityChange);
    document.removeEventListener('pointerdown', onDocPointerDown);
    window.removeEventListener('pageshow', onPageShow);
    window.removeEventListener('online', onOnline);
    renderer.destroy();
    pad.destroy();
    keyboard.destroy();
    try {
      void wakeLock?.release();
    } catch {}
    const old = ws;
    ws = null;
    try {
      old?.close(1000, 'logout');
    } catch {}
  };

  document.getElementById('btn-logout')?.addEventListener('click', () => {
    cleanup();
    saveSecret('');
    clearCookieAuth();
    renderTokenGate();
  });

  const connect = async () => {
    if (loggedOut || isConnecting) return;
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;

    isConnecting = true;
    const myGen = ++connectGen;
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }

    const scheduleReconnect = (delayMs?: number) => {
      isConnecting = false;
      if (loggedOut || myGen !== connectGen || document.hidden) return;
      if (reconnectTimer) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      const waitMs = delayMs ?? reconnectDelayMs;
      if (delayMs === undefined) {
        reconnectDelayMs = Math.min(3000, Math.round(reconnectDelayMs * 1.5));
      }
      reconnectTimer = window.setTimeout(() => {
        reconnectTimer = null;
        void connect();
      }, waitMs);
    };

    // Check auth / Manual Gate approval BEFORE opening WebSocket
    try {
      const checkUrl = `/api/check?token=${encodeURIComponent(activeSecret)}&device=${encodeURIComponent(deviceLabel)}&device_id=${encodeURIComponent(deviceId)}&req_id=${encodeURIComponent(reqId)}`;
      const res = await fetch(checkUrl);
      if (loggedOut || myGen !== connectGen) {
        isConnecting = false;
        return;
      }

      if (res.status === 401) {
        if (!triedStoredFallback) {
          triedStoredFallback = true;
          let fallback = '';
          try {
            fallback = localStorage.getItem(TOKEN_KEY) || '';
          } catch {}
          if (!fallback || fallback === activeSecret) fallback = readCookieAuth();
          if (fallback && fallback !== activeSecret) {
            activeSecret = fallback;
            isConnecting = false;
            void connect();
            return;
          }
        }
        isConnecting = false;
        cleanup();
        saveSecret('');
        clearCookieAuth();
        renderTokenGate('PIN / Token salah — cek PIN di PC');
        return;
      }
      if (res.status === 403) {
        isConnecting = false;
        cleanup();
        renderTokenGate('Akses ditolak di laptop (Manual Gate)');
        return;
      }
      if (res.status === 409) {
        statusPill.textContent = 'LOCK';
        statusPill.className = 'pill warn';
        screenBadge.style.display = 'block';
        screenBadge.textContent = 'SINGLE-SESSION LOCK // PERANGKAT LAIN AKTIF';
        scheduleReconnect(3000);
        return;
      }
      if (res.status === 202) {
        try {
          const data = (await res.json()) as { req_id?: string };
          if (data.req_id) reqId = data.req_id;
        } catch {}
        statusPill.textContent = 'WAIT';
        statusPill.className = 'pill warn';
        screenBadge.style.display = 'block';
        screenBadge.textContent = 'MENUNGGU PERSETUJUAN DI LAPTOP (MANUAL GATE)...';
        scheduleReconnect(1200);
        return;
      }
      if (res.ok) {
        try {
          const data = (await res.json()) as { token?: string; device_id?: string };
          if (data.device_id && /^[a-zA-Z0-9_-]{8,32}$/.test(data.device_id)) {
            try {
              localStorage.setItem(DEVICE_ID_KEY, data.device_id);
            } catch {}
          }
          if (data.token) {
            activeSecret = data.token;
            saveSecret(data.token);
            const curParams = new URLSearchParams(window.location.search);
            if (curParams.has('pin') || curParams.has('token')) {
              const modeParam = curParams.get('mode');
              const cleanUrl =
                window.location.pathname +
                (modeParam ? `?mode=${encodeURIComponent(modeParam)}` : '');
              window.history.replaceState(null, '', cleanUrl);
            }
          }
        } catch {}
      }
    } catch {
      statusPill.textContent = 'OFF';
      statusPill.className = 'pill warn';
      scheduleReconnect(1500);
      return;
    }

    if (loggedOut || myGen !== connectGen) {
      isConnecting = false;
      return;
    }

    const prev = ws;
    ws = null;
    try {
      prev?.close();
    } catch {}

    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${proto}//${window.location.host}/ws?token=${encodeURIComponent(activeSecret)}&req_id=${encodeURIComponent(reqId)}&device=${encodeURIComponent(deviceLabel)}&device_id=${encodeURIComponent(deviceId)}`;
    const socket = new WebSocket(wsUrl);
    socket.binaryType = 'arraybuffer';
    ws = socket;

    socket.onopen = () => {
      if (ws !== socket || loggedOut || myGen !== connectGen) {
        try {
          socket.close();
        } catch {}
        return;
      }
      isConnecting = false;
      reconnectDelayMs = 1000;
      reqId = '';
      statusPill.textContent = '● LIVE';
      statusPill.className = 'pill live';
      if (!hasRenderedFrame) {
        screenBadge.style.display = 'block';
        screenBadge.textContent = 'WAITING DXGI FRAME...';
      } else {
        screenBadge.style.display = 'none';
      }
      syncStreamState();
      if (socket.readyState === WebSocket.OPEN) {
        socket.send(encodeRttPing(Math.floor(performance.now()) >>> 0, lastRttMs));
      }
      if (pingTimer) clearInterval(pingTimer);
      pingTimer = window.setInterval(() => {
        if (ws === socket && socket.readyState === WebSocket.OPEN) {
          socket.send(encodeRttPing(Math.floor(performance.now()) >>> 0, lastRttMs));
        }
      }, 2500);
    };

    socket.onmessage = (ev) => {
      if (ws !== socket || loggedOut) return;
      if (!(ev.data instanceof ArrayBuffer)) return;
      rxBytesWindow += ev.data.byteLength;
      rxBytesTotal += ev.data.byteLength;

      const pkt = decodeHostPacket(ev.data);
      if (!pkt) return;
      if (pkt.type === 'frame') {
        hasRenderedFrame = true;
        screenBadge.style.display = 'none';
        const ackNow = !renderer.isBusy();
        if (ackNow && socket.readyState === WebSocket.OPEN) {
          socket.send(encodeFrameAck());
        }
        const onDecoded = ackNow
          ? undefined
          : () => {
              if (ws === socket && socket.readyState === WebSocket.OPEN) {
                socket.send(encodeFrameAck());
              }
            };
        renderer.pushFrame(pkt.jpeg, pkt.width, pkt.height, onDecoded);
      } else if (pkt.type === 'patch') {
        hasRenderedFrame = true;
        screenBadge.style.display = 'none';
        const ackNow = !renderer.isBusy();
        if (ackNow && socket.readyState === WebSocket.OPEN) {
          socket.send(encodeFrameAck());
        }
        const onDecoded = ackNow
          ? undefined
          : () => {
              if (ws === socket && socket.readyState === WebSocket.OPEN) {
                socket.send(encodeFrameAck());
              }
            };
        renderer.pushPatch(pkt.jpeg, pkt.x, pkt.y, pkt.w, pkt.h, pkt.fullW, pkt.fullH, onDecoded);
      } else if (pkt.type === 'cursor') {
        renderer.updateCursor(pkt.x, pkt.y);
      } else if (pkt.type === 'pong') {
        const nowMs = Math.floor(performance.now()) >>> 0;
        lastRttMs = Math.max(1, (nowMs - pkt.tsMs) >>> 0);
        pad.setMinMoveInterval(lastRttMs > 45 ? 25 : 16);
        updateTelemetryText();
      }
    };

    socket.onerror = () => {
      if (ws !== socket || loggedOut) return;
    };

    socket.onclose = () => {
      if (ws !== socket) return;
      ws = null;
      isConnecting = false;
      if (pingTimer) {
        clearInterval(pingTimer);
        pingTimer = null;
      }
      if (dragLocked) {
        dragLocked = false;
        btnDrag.classList.remove('btn-active');
        btnDrag.textContent = 'DRAG';
      }
      if (loggedOut) return;
      statusPill.textContent = 'OFF';
      statusPill.className = 'pill warn';
      if (!document.hidden) {
        scheduleReconnect();
      }
    };
  };

  void connect();
}

if (window.location.pathname.startsWith('/host')) {
  document.documentElement.setAttribute('data-theme', 'dark');
  bootHostConsole(app);
} else {
  const initialSecret = readInitialSecret();
  if (initialSecret) {
    bootRemote(initialSecret);
  } else {
    renderTokenGate();
  }
}
