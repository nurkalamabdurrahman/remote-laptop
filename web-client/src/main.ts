import './style.css';
import type { AudioPlayer as AudioPlayerType } from './audio';
import { ConnectionHealthMonitor } from './connectionHealth';
import type { H264StreamDecoder as H264StreamDecoderType } from './h264Decoder';
import { KeyboardController } from './keyboard';
import {
  ACTION,
  MOUSE_BTN,
  decodeHostPacket,
  encodeAudioConfig,
  encodeFrameAck,
  encodeMouseButton,
  encodeRequestKeyframe,
  encodeRttPing,
  encodeSetCodec,
  encodeStreamConfig,
  encodeVkKey,
} from './protocol';
import { ScreenRenderer } from './renderer';
import { RtcRemoteClient, type SmoothMode } from './rtcClient';
import { TouchpadController } from './touchpad';
import { WebGLVideoRenderer, type SharpnessMode } from './webglRenderer';

const APP_VERSION = '1.8.4';
const TOKEN_KEY = 'remote_laptop_rust_token_v1';
const DEVICE_ID_KEY = 'remote_laptop_device_id_v1';
const THEME_KEY = 'remote_laptop_theme_v1';
const QUALITY_KEY = 'remote_laptop_quality_v1';
const SMOOTH_MODE_KEY = 'remote_laptop_smooth_mode_v1';
const SHARPNESS_KEY = 'remote_laptop_sharpness_v2';
const VIBRANCE_KEY = 'remote_laptop_vibrance_v1';
const HUD_KEY = 'remote_laptop_hud_v1';
const DIRECT_TOUCH_KEY = 'remote_laptop_direct_touch_v1';
const SHORTCUT_BAR_KEY = 'remote_laptop_shortcut_bar_v1';
const SENS_KEY = 'remote_laptop_sens_v1';
const LIP_SYNC_KEY = 'remote_laptop_lip_sync_v1';

type LayoutMode = 'split' | 'screen' | 'pad';
type QualityPreset = 'ultra' | 'eco' | 'norm' | 'hd';

const PRESETS: Record<
  QualityPreset,
  { label: string; desc: string; quality: number; fps: number; maxBackingW: number }
> = {
  ultra: { label: 'Super Hemat', desc: '15fps · 32k mono', quality: 28, fps: 15, maxBackingW: 640 },
  eco: { label: 'Hemat', desc: 'Irit kuota', quality: 36, fps: 24, maxBackingW: 768 },
  norm: { label: 'Normal', desc: 'Seimbang', quality: 54, fps: 30, maxBackingW: 1024 },
  hd: { label: 'HD', desc: 'Jernih 35fps', quality: 78, fps: 35, maxBackingW: 1920 },
};

const app = document.getElementById('app')!;

function readBoolPref(key: string, fallback = false): boolean {
  try {
    const v = localStorage.getItem(key);
    if (v === '1' || v === 'true') return true;
    if (v === '0' || v === 'false') return false;
  } catch {}
  return fallback;
}

function saveBoolPref(key: string, val: boolean): void {
  try {
    localStorage.setItem(key, val ? '1' : '0');
  } catch {}
}

function readSensPref(): number {
  try {
    const v = Number(localStorage.getItem(SENS_KEY));
    if (Number.isFinite(v) && v >= 0.6 && v <= 3.5) return Number(v.toFixed(1));
  } catch {}
  return 1.6;
}

function saveSensPref(val: number): void {
  try {
    localStorage.setItem(SENS_KEY, val.toFixed(1));
  } catch {}
}

function haptic(ms = 10): void {
  try {
    navigator.vibrate?.(ms);
  } catch {}
}

function isTailscaleHost(host: string): boolean {
  return (
    /^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(host) ||
    /\.ts\.net$/i.test(host)
  );
}

function readInitialPreset(): QualityPreset {
  const modeParam = new URLSearchParams(window.location.search).get('mode');
  if (modeParam === 'ultra' || modeParam === 'eco' || modeParam === 'norm' || modeParam === 'hd') {
    return modeParam;
  }
  try {
    const saved = localStorage.getItem(QUALITY_KEY);
    if (saved === 'ultra' || saved === 'eco' || saved === 'norm' || saved === 'hd') {
      return saved;
    }
  } catch {}
  return 'norm';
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

function readInitialSecret(): string {
  const params = new URLSearchParams(window.location.search);
  const urlSecret = (params.get('pin') || params.get('token') || '').trim();
  if (urlSecret) return urlSecret;
  try {
    const stored = localStorage.getItem(TOKEN_KEY) || '';
    if (stored) return stored;
  } catch {}
  return '';
}

function saveSecret(secret: string): void {
  try {
    if (secret) localStorage.setItem(TOKEN_KEY, secret);
    else localStorage.removeItem(TOKEN_KEY);
  } catch {}
}

function resetDeviceId(): void {
  try {
    localStorage.removeItem(DEVICE_ID_KEY);
  } catch {}
}

function clearCookieAuth(): Promise<void> {
  try {
    document.cookie = 'rl_auth=; Path=/; Max-Age=0; SameSite=Lax';
  } catch {}
  return fetch('/api/logout', { method: 'POST', keepalive: true }).then(
    () => undefined,
    () => undefined
  );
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
  return 'Browser HP';
}

function formatTotalMb(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

// Auto-cleanup legacy Service Workers / caches from older PWA versions
function cleanupLegacyServiceWorkers(): void {
  try {
    if ('serviceWorker' in navigator) {
      navigator.serviceWorker
        .getRegistrations()
        .then((regs) => {
          regs.forEach((r) => void r.unregister());
        })
        .catch(() => {});
    }
    if ('caches' in window) {
      caches
        .keys()
        .then((keys) => {
          keys
            .filter((k) => k.startsWith('remote-laptop'))
            .forEach((k) => void caches.delete(k));
        })
        .catch(() => {});
    }
  } catch {}
}

function renderTokenGate(errorText = ''): void {
  applySavedTheme('dark');
  app.innerHTML = `
    <div class="auth-gate">
      <div class="auth-card">
        <div class="auth-brand mono">REMOTE.LAPTOP · v${APP_VERSION}</div>
        <h1 class="auth-title">Hubungkan ke Laptop</h1>
        <p class="auth-sub">Masukkan 6-digit PIN yang tampil di layar laptop, atau scan QR langsung dari kamera HP.</p>
        <input
          id="token-input"
          class="input-raw mono"
          type="text"
          inputmode="numeric"
          autocomplete="one-time-code"
          placeholder="Contoh: 123456"
        />
        ${errorText ? `<div class="auth-error">${errorText}</div>` : ''}
        <button id="token-submit" class="btn btn-invert auth-submit">Hubungkan</button>
      </div>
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
  let deviceId = getOrCreateDeviceId();
  let triedStoredFallback = false;
  let theme = applySavedTheme('light');
  let layout: LayoutMode = 'split';
  let qualityMode: QualityPreset = readInitialPreset();
  let smoothMode: SmoothMode = (() => {
    try {
      const saved = localStorage.getItem(SMOOTH_MODE_KEY);
      if (saved === 'smooth' || saved === 'responsive') return saved;
    } catch {}
    return isTailscaleHost(window.location.hostname) ? 'smooth' : 'responsive';
  })();
  let lipSyncMs = (() => {
    try {
      const raw = Number(localStorage.getItem(LIP_SYNC_KEY));
      if (Number.isFinite(raw)) return Math.max(-100, Math.min(100, Math.round(raw)));
    } catch {}
    return 0;
  })();
  let sharpnessMode: SharpnessMode = (() => {
    try {
      const saved = localStorage.getItem(SHARPNESS_KEY);
      if (saved === 'off' || saved === 'soft' || saved === 'crisp') return saved;
    } catch {}
    return 'off';
  })();
  let vibranceEnabled = readBoolPref(VIBRANCE_KEY, false);
  let dragLocked = false;
  let audioEnabled = false;
  let muteLaptop = false;
  let hudEnabled = readBoolPref(HUD_KEY, false);
  let directTouch = readBoolPref(DIRECT_TOUCH_KEY, false);
  let fsModeOverride: boolean | null = null;
  const landscapeMq =
    window.matchMedia?.('(orientation: landscape) and (max-height: 540px)') ?? null;
  let shortcutBarOpen = readBoolPref(SHORTCUT_BAR_KEY, false);
  let initialSens = readSensPref();
  let activeCodecLabel: 'RTC' | 'H264' | 'JPG' = 'JPG';
  let lastLossPct = 0;
  let lastJitterMs = 0;
  let lastDecodeMs = 0;
  let lastDroppedFrames = 0;
  let hostBltMs = 0;
  let hostEncMs = 0;
  let hostBweScale = 100;
  let pcCpuPct = -1;
  let pcRamPct = -1;
  let pcBattPct = 255;
  let pcCharging = false;
  let streamW = 0;
  let streamH = 0;
  let rtcClient: RtcRemoteClient | null = null;
  let ws: WebSocket | null = null;
  let inputWs: WebSocket | null = null;
  let audioWs: WebSocket | null = null;
  let lastRttMs = 20;
  const netConn = (navigator as unknown as { connection?: EventTarget & { type?: string } }).connection;
  const health = new ConnectionHealthMonitor(netConn?.type ?? '');
  let wsFallbackWarned = false;
  let audioUnlockBound = false;
  let pingTimer: number | null = null;
  let reconnectTimer: number | null = null;
  let inputReconnectTimer: number | null = null;
  let audioReconnectTimer: number | null = null;
  let toastTimer: number | null = null;
  let fabHideTimer: number | null = null;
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
  let fabExpanded = false;
  const deviceLabel = detectDeviceLabel();

  app.innerHTML = `
    <div class="shell" id="remote-shell">
      <header class="topbar">
        <button class="status-chip state-conn" id="ws-status" type="button" title="Ketuk untuk melihat info koneksi">
          <span class="status-dot"></span>
          <span id="ws-status-text">Menyambung</span>
        </button>

        <div class="seg-group" role="tablist" aria-label="Mode tampilan">
          <button class="btn seg-btn btn-invert" data-layout="split" type="button">Split</button>
          <button class="btn seg-btn" data-layout="screen" type="button">Layar</button>
          <button class="btn seg-btn" data-layout="pad" type="button">Pad</button>
        </div>

        <div class="topbar-right">
          <button class="btn top-btn" id="btn-audio" type="button">Suara</button>
          <button class="btn top-btn" id="btn-menu" type="button">Menu</button>
        </div>
      </header>

      <div class="shortcut-bar ${shortcutBarOpen ? 'open' : ''}" id="shortcut-bar">
        <button class="btn sc-btn" id="sc-clip" type="button">Clipboard</button>
        <button class="btn sc-btn" id="sc-files" type="button">File Drop</button>
        <button class="btn sc-btn" id="sc-alt-tab" type="button">Pindah App</button>
        <button class="btn sc-btn" id="sc-win-d" type="button">Desktop</button>
        <button class="btn sc-btn" id="sc-ctrl-c" type="button">Salin</button>
        <button class="btn sc-btn" id="sc-ctrl-v" type="button">Tempel</button>
        <button class="btn sc-btn" id="sc-ctrl-z" type="button">Undo</button>
        <button class="btn sc-btn" id="sc-esc" type="button">Esc</button>
        <button class="btn sc-btn" id="sc-play" type="button">Play/Pause</button>
        <button class="btn sc-btn" id="sc-vol-down" type="button">Vol -</button>
        <button class="btn sc-btn" id="sc-vol-up" type="button">Vol +</button>
        <button class="btn sc-btn" id="sc-mute" type="button">Mute</button>
        <button class="btn sc-btn" id="sc-task" type="button">Task Mgr</button>
        <button class="btn sc-btn btn-accent" id="sc-lock" type="button">Kunci PC</button>
      </div>

      <main class="workspace mode-split" id="workspace">
        <section class="screen-pane" id="screen-pane">
          <canvas id="screen-canvas"></canvas>
          <video class="screen-video" id="screen-video" autoplay muted playsinline></video>
          <canvas class="screen-gl" id="screen-gl"></canvas>
          <div class="remote-cursor" id="remote-cursor">
            <canvas class="remote-cursor-canvas" id="remote-cursor-canvas"></canvas>
          </div>
          <div class="touch-ripple" id="touch-ripple"></div>
          <div class="hud-overlay mono" id="hud-overlay" style="display: ${hudEnabled ? 'block' : 'none'};">v${APP_VERSION} · Menyambung...</div>
          <div class="screen-badge" id="screen-badge">Menghubungkan ke laptop...</div>
          <button class="zoom-pill" id="btn-zoom-reset" type="button">Reset Zoom</button>
        </section>

        <section class="pad-pane">
          <div class="action-bar">
            <button class="btn action-btn" id="btn-lclk" type="button">Klik Kiri</button>
            <button class="btn action-btn" id="btn-drag" type="button">Tahan</button>
            <button class="btn action-btn" id="btn-rclk" type="button">Klik Kanan</button>
            <button class="btn action-btn btn-invert" id="btn-kb" type="button">Keyboard</button>
          </div>
          <div class="touchpad-surface" id="touchpad-surface">
            <span class="pad-watermark">Area Trackpad</span>
            <span class="pad-guide">Geser = Kursor · Ketuk = Klik · 2 Jari Ketuk = Klik Kanan · 2 Jari Geser = Scroll</span>
          </div>
        </section>
      </main>

      <div class="landscape-fab" id="landscape-fab">
        <button class="fab-toggle" id="fab-toggle" type="button">Kontrol</button>
        <div class="fab-actions" id="fab-actions">
          <div class="fab-row fab-media-row">
            <button class="btn fab-btn" id="fab-rew" type="button" title="Mundur 10 detik">⏪ 10s</button>
            <button class="btn fab-btn" id="fab-play" type="button" title="Play / Pause">⏯</button>
            <button class="btn fab-btn" id="fab-fwd" type="button" title="Maju 10 detik">10s ⏩</button>
            <button class="btn fab-btn" id="fab-vdown" type="button" title="Volume turun">Vol-</button>
            <button class="btn fab-btn" id="fab-vup" type="button" title="Volume naik">Vol+</button>
            <button class="btn fab-btn" id="fab-vidfs" type="button" title="Fullscreen Video (F)">F</button>
            <button class="btn fab-btn" id="fab-tab-prev" type="button" title="Tab Sebelumnya">Tab◀</button>
            <button class="btn fab-btn" id="fab-tab-next" type="button" title="Tab Berikutnya">Tab▶</button>
          </div>
          <div class="fab-row">
            <button class="btn fab-btn" id="fab-touch-mode" type="button">Mode: Sentuh</button>
            <button class="btn fab-btn" id="fab-zoom" type="button">Zoom 1×</button>
            <button class="btn fab-btn" id="fab-files" type="button">File</button>
            <button class="btn fab-btn" id="fab-menu" type="button">Menu</button>
            <button class="btn fab-btn" id="fab-kb" type="button">Keyboard</button>
            <button class="btn fab-btn" id="fab-audio" type="button">Suara</button>
            <button class="btn fab-btn btn-accent" id="fab-exit" type="button">Keluar Penuh</button>
          </div>
        </div>
      </div>

      <section class="kb-dock" id="kb-dock"></section>

      <audio id="rtc-audio" playsinline style="display: none;"></audio>

      <div class="toast" id="toast" role="status" aria-live="polite"></div>

      <!-- Settings Bottom Sheet -->
      <div class="sheet-backdrop" id="settings-sheet" style="display: none;">
        <div class="bottom-sheet" role="dialog" aria-label="Pengaturan">
          <div class="sheet-head">
            <div>
              <div class="sheet-title">Pengaturan</div>
              <div class="sheet-meta mono" id="sheet-meta">v${APP_VERSION} · -- ms · 0.0 MB</div>
            </div>
            <button class="btn btn-xs" id="btn-settings-close" type="button">Tutup ✕</button>
          </div>

          <div class="sheet-section">
            <div class="sheet-label">Kualitas Video</div>
            <div class="choice-grid-2">
              <button class="btn choice-card" data-quality="ultra" type="button">
                <span class="choice-title">Super Hemat</span>
                <span class="choice-sub">15fps · 32k mono</span>
              </button>
              <button class="btn choice-card" data-quality="eco" type="button">
                <span class="choice-title">Hemat</span>
                <span class="choice-sub">Irit kuota</span>
              </button>
              <button class="btn choice-card" data-quality="norm" type="button">
                <span class="choice-title">Normal</span>
                <span class="choice-sub">Seimbang</span>
              </button>
              <button class="btn choice-card" data-quality="hd" type="button">
                <span class="choice-title">HD</span>
                <span class="choice-sub">Jernih 35fps</span>
              </button>
            </div>
          </div>

          <div class="sheet-section">
            <div class="sheet-label">Prioritas Layar</div>
            <div class="choice-grid-2">
              <button class="btn choice-card" data-smooth="smooth" type="button">
                <span class="choice-title">Halus / Film</span>
                <span class="choice-sub">Minim patah (20–40ms)</span>
              </button>
              <button class="btn choice-card" data-smooth="responsive" type="button">
                <span class="choice-title">Responsif / Kerja</span>
                <span class="choice-sub">Input kilat (0–15ms)</span>
              </button>
            </div>
          </div>

          <div class="sheet-section">
            <div class="sheet-label">Ketajaman Render (CAS)</div>
            <div class="choice-grid-3">
              <button class="btn choice-btn" data-sharpness="off" type="button">Mati</button>
              <button class="btn choice-btn" data-sharpness="soft" type="button">Halus</button>
              <button class="btn choice-btn" data-sharpness="crisp" type="button">Tajam</button>
            </div>
            <button class="btn sheet-action ${vibranceEnabled ? 'btn-active' : ''}" id="btn-vibrance" type="button" style="margin-top: 6px; width: 100%;">Warna Hidup (Vibrance): ${vibranceEnabled ? 'Aktif' : 'Mati'}</button>
          </div>

          <div class="sheet-section">
            <div class="sheet-label">Cara Kontrol Layar</div>
            <div class="choice-grid-2">
              <button class="btn choice-btn" id="mode-rel" type="button">Trackpad</button>
              <button class="btn choice-btn" id="mode-abs" type="button">Sentuh Langsung</button>
            </div>
            <div class="sheet-desc" id="touch-mode-desc"></div>
          </div>

          <div class="sheet-section">
            <div class="sheet-label-row">
              <span class="sheet-label">Kecepatan Kursor</span>
              <span class="mono sheet-value" id="sens-label">${initialSens.toFixed(1)}x</span>
            </div>
            <div class="slider-row">
              <button class="btn btn-xs" id="sens-down" type="button">-</button>
              <input class="sens-slider" id="sens-slider" type="range" min="0.6" max="3.5" step="0.1" value="${initialSens.toFixed(1)}" />
              <button class="btn btn-xs" id="sens-up" type="button">+</button>
            </div>
          </div>

          <div class="sheet-section">
            <div class="sheet-label">Alat & Tampilan</div>
            <div class="choice-grid-2">
              <button class="btn sheet-action" id="btn-clip-menu" type="button">Clipboard HP ↔ PC</button>
              <button class="btn sheet-action" id="btn-files-menu" type="button">File Drop HP ↔ PC</button>
              <button class="btn sheet-action ${shortcutBarOpen ? 'btn-active' : ''}" id="btn-shortcuts-menu" type="button">Tombol Pintas: ${shortcutBarOpen ? 'Aktif' : 'Mati'}</button>
              <button class="btn sheet-action" id="btn-fs" type="button">Layar Penuh</button>
              <button class="btn sheet-action" id="btn-theme" type="button">${theme === 'light' ? 'Tema Gelap' : 'Tema Terang'}</button>
              <button class="btn sheet-action ${hudEnabled ? 'btn-active' : ''}" id="btn-hud" type="button">Profiler HUD: ${hudEnabled ? 'Aktif' : 'Mati'}</button>
              <button class="btn sheet-action btn-accent" id="btn-logout" type="button">Putuskan Sesi</button>
            </div>
          </div>
        </div>
      </div>

      <!-- Audio Bottom Sheet -->
      <div class="sheet-backdrop" id="audio-sheet" style="display: none;">
        <div class="bottom-sheet" role="dialog" aria-label="Suara Laptop dan HP">
          <div class="sheet-head">
            <div>
              <div class="sheet-title">Suara Laptop & HP</div>
              <div class="sheet-meta">Atur tujuan output suara</div>
            </div>
            <div style="display: inline-flex; gap: 6px;">
              <button class="btn btn-xs" id="btn-aud-refresh" type="button">Muat Ulang</button>
              <button class="btn btn-xs" id="btn-audio-close" type="button">Tutup ✕</button>
            </div>
          </div>

          <div class="sheet-section">
            <div class="choice-grid-2">
              <button class="btn choice-btn" id="btn-aud-phone" type="button">Putar Suara di HP</button>
              <button class="btn choice-btn" id="btn-aud-mute" type="button">Bisukan Laptop</button>
            </div>
            <div class="sheet-desc">Catatan: pada beberapa driver audio laptop (Realtek), membisukan speaker laptop juga ikut membisukan suara di HP.</div>
          </div>

          <div class="sheet-section">
            <div class="sheet-label" style="display: flex; align-items: center; justify-content: space-between; gap: 8px;">
              <span>Sinkronisasi Suara (Lip-Sync)</span>
              <span style="display: inline-flex; align-items: center; gap: 6px;">
                <span class="mono" id="aud-lipsync-label">${lipSyncMs === 0 ? '0 ms' : `${lipSyncMs > 0 ? '+' : ''}${lipSyncMs} ms`}</span>
                <button class="btn btn-xs" id="btn-lipsync-reset" type="button">Reset</button>
              </span>
            </div>
            <input type="range" id="aud-lipsync" min="-100" max="100" step="10" value="${lipSyncMs}" style="width: 100%;" />
            <div class="sheet-desc">Geser ke kanan (+) untuk menunda suara, ke kiri (−) untuk menunda video.</div>
          </div>

          <div class="sheet-section">
            <div class="sheet-label">Pilih Speaker / Headset Laptop</div>
            <div class="audio-dev-list" id="audio-device-list">
              <div class="sheet-desc">Memuat daftar perangkat suara...</div>
            </div>
          </div>
        </div>
      </div>

      <!-- Clipboard Modal -->
      <div class="sheet-backdrop" id="clip-modal" style="display: none;">
        <div class="bottom-sheet" role="dialog" aria-label="Clipboard 2-Arah">
          <div class="sheet-head">
            <div>
              <div class="sheet-title">Clipboard HP ↔ PC</div>
              <div class="sheet-meta">Kirim teks / link / OTP antar perangkat</div>
            </div>
            <button class="btn btn-xs" id="btn-clip-close" type="button">Tutup ✕</button>
          </div>
          <div class="sheet-section">
            <textarea id="clip-text" class="clip-textarea mono" rows="4" placeholder="Tempel teks, tautan, atau kode di sini..."></textarea>
            <div class="sheet-desc" id="clip-status" style="min-height: 16px;"></div>
            <button class="btn btn-invert" id="btn-clip-paste" type="button" style="width: 100%; min-height: 42px;">Kirim & Tempel di Laptop (Ctrl+V)</button>
            <div class="choice-grid-2">
              <button class="btn sheet-action" id="btn-clip-send" type="button">Salin ke Laptop</button>
              <button class="btn sheet-action" id="btn-clip-pull" type="button">Ambil dari Laptop</button>
            </div>
          </div>
        </div>
      </div>

      <!-- Quick File Drop Sheet -->
      <div class="sheet-backdrop" id="files-sheet" style="display: none;">
        <div class="bottom-sheet" role="dialog" aria-label="File Drop HP dan Laptop">
          <div class="sheet-head">
            <div>
              <div class="sheet-title">File Drop HP ↔ Laptop</div>
              <div class="sheet-meta mono" id="files-dir">Downloads\\RemoteLaptop</div>
            </div>
            <div style="display: inline-flex; gap: 6px;">
              <button class="btn btn-xs" id="btn-files-refresh" type="button">Muat Ulang</button>
              <button class="btn btn-xs" id="btn-files-close" type="button">Tutup ✕</button>
            </div>
          </div>

          <div class="sheet-section">
            <input id="file-upload-input" type="file" multiple style="display: none;" />
            <button class="btn btn-invert" id="btn-file-upload" type="button" style="width: 100%; min-height: 42px;">Kirim File dari HP ke Laptop (maks 100 MB)</button>
            <div class="sheet-desc" id="files-status" style="min-height: 16px;"></div>
          </div>

          <div class="sheet-section">
            <div class="sheet-label">Daftar File di Folder Laptop</div>
            <div class="file-list" id="file-list">
              <div class="sheet-desc">Memuat daftar file...</div>
            </div>
          </div>
        </div>
      </div>
    </div>
  `;

  const shell = document.getElementById('remote-shell')!;
  const statusChip = document.getElementById('ws-status')!;
  const statusText = document.getElementById('ws-status-text')!;
  const sheetMeta = document.getElementById('sheet-meta')!;
  const workspace = document.getElementById('workspace')!;
  const screenPane = document.getElementById('screen-pane')!;
  const screenBadge = document.getElementById('screen-badge')!;
  const btnZoomReset = document.getElementById('btn-zoom-reset')!;
  const canvas = document.getElementById('screen-canvas') as HTMLCanvasElement;
  const videoEl = document.getElementById('screen-video') as HTMLVideoElement;
  const glCanvas = document.getElementById('screen-gl') as HTMLCanvasElement;
  const cursorCanvas = document.getElementById('remote-cursor-canvas') as HTMLCanvasElement;
  const touchRippleEl = document.getElementById('touch-ripple')!;
  const rtcAudioEl = document.getElementById('rtc-audio') as HTMLAudioElement;
  const cursorEl = document.getElementById('remote-cursor');
  const padSurface = document.getElementById('touchpad-surface')!;
  const hudOverlay = document.getElementById('hud-overlay')!;
  const shortcutBar = document.getElementById('shortcut-bar')!;
  const toastEl = document.getElementById('toast')!;
  const fabEl = document.getElementById('landscape-fab')!;
  const fabToggle = document.getElementById('fab-toggle')!;
  const btnKb = document.getElementById('btn-kb')!;
  const btnDrag = document.getElementById('btn-drag')!;
  const btnAudio = document.getElementById('btn-audio')!;
  const btnMenu = document.getElementById('btn-menu')!;
  const fabTouchMode = document.getElementById('fab-touch-mode')!;
  const fabZoom = document.getElementById('fab-zoom')!;

  const settingsSheet = document.getElementById('settings-sheet')!;
  const audioSheet = document.getElementById('audio-sheet')!;
  const clipModal = document.getElementById('clip-modal')!;
  const filesSheet = document.getElementById('files-sheet')!;
  const fileUploadInput = document.getElementById('file-upload-input') as HTMLInputElement;
  const filesDirEl = document.getElementById('files-dir')!;
  const filesStatusEl = document.getElementById('files-status')!;
  const fileListEl = document.getElementById('file-list')!;
  const btnVibrance = document.getElementById('btn-vibrance')!;
  const modeRelBtn = document.getElementById('mode-rel')!;
  const modeAbsBtn = document.getElementById('mode-abs')!;
  const touchModeDesc = document.getElementById('touch-mode-desc')!;
  const sensSlider = document.getElementById('sens-slider') as HTMLInputElement;
  const sensLabel = document.getElementById('sens-label')!;
  const btnHud = document.getElementById('btn-hud')!;
  const btnShortcutsMenu = document.getElementById('btn-shortcuts-menu')!;
  const btnFs = document.getElementById('btn-fs')!;
  const btnTheme = document.getElementById('btn-theme')!;
  const btnAudPhone = document.getElementById('btn-aud-phone')!;
  const btnAudMute = document.getElementById('btn-aud-mute')!;
  const audLipSyncSlider = document.getElementById('aud-lipsync') as HTMLInputElement;
  const audLipSyncLabel = document.getElementById('aud-lipsync-label')!;
  const btnLipSyncReset = document.getElementById('btn-lipsync-reset')!;
  const audioDeviceList = document.getElementById('audio-device-list')!;
  const clipText = document.getElementById('clip-text') as HTMLTextAreaElement;
  const clipStatus = document.getElementById('clip-status')!;

  const showToast = (msg: string) => {
    toastEl.textContent = msg;
    toastEl.classList.add('show');
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => {
      toastEl.classList.remove('show');
      toastTimer = null;
    }, 1800);
  };

  const setStatus = (state: 'live' | 'conn' | 'off', label: string) => {
    statusChip.className = `status-chip state-${state}`;
    statusText.textContent = label;
  };

  const resetFabIdle = () => {
    fabEl.classList.remove('idle');
    if (fabHideTimer) clearTimeout(fabHideTimer);
    fabHideTimer = window.setTimeout(() => {
      if (!fabExpanded) fabEl.classList.add('idle');
    }, 3000);
  };
  const setFabExpanded = (next: boolean) => {
    fabExpanded = next;
    fabEl.classList.toggle('expanded', next);
    resetFabIdle();
  };
  fabToggle.addEventListener('click', () => {
    haptic(6);
    setFabExpanded(!fabExpanded);
  });
  screenPane.addEventListener('pointerdown', resetFabIdle);
  resetFabIdle();

  const syncRtcStatsActive = () => {
    rtcClient?.setStatsActive(hudEnabled || settingsSheet.style.display === 'flex');
  };

  const openSheet = (el: HTMLElement) => {
    settingsSheet.style.display = 'none';
    audioSheet.style.display = 'none';
    clipModal.style.display = 'none';
    filesSheet.style.display = 'none';
    el.style.display = 'flex';
    setFabExpanded(false);
    syncRtcStatsActive();
  };
  const closeAllSheets = () => {
    settingsSheet.style.display = 'none';
    audioSheet.style.display = 'none';
    clipModal.style.display = 'none';
    filesSheet.style.display = 'none';
    syncRtcStatsActive();
  };
  [settingsSheet, audioSheet, clipModal, filesSheet].forEach((backdrop) => {
    backdrop.addEventListener('click', (e) => {
      if (e.target === backdrop) closeAllSheets();
    });
  });

  // Lazy-loaded fallback AudioPlayer (not downloaded or allocated when WebRTC Opus is active!)
  let audioPlayer: AudioPlayerType | null = null;
  const ensureAudioPlayer = async (): Promise<AudioPlayerType> => {
    if (audioPlayer) return audioPlayer;
    const mod = await import('./audio');
    if (!audioPlayer) {
      audioPlayer = new mod.AudioPlayer({
        onMediaPlay: () => {
          if (!audioEnabled && !loggedOut) {
            void selectAudioTarget('phone', muteLaptop);
          }
        },
        onMediaPause: () => {
          if (audioEnabled) {
            void selectAudioTarget('laptop');
          }
        },
      });
    }
    return audioPlayer;
  };

  const sendBinary = (buf: ArrayBuffer) => {
    if (rtcClient && rtcClient.isConnected() && rtcClient.sendFast(buf)) {
      return;
    }
    if (inputWs && inputWs.readyState === WebSocket.OPEN) {
      inputWs.send(buf);
      return;
    }
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(buf);
    }
  };

  const sendControlBinary = (buf: ArrayBuffer) => {
    if (rtcClient && rtcClient.isControlOpen() && rtcClient.sendControl(buf)) {
      return;
    }
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(buf);
    }
  };

  const isVideoPaused = () => layout === 'pad' || document.hidden;

  const getTransportName = () =>
    activeCodecLabel === 'RTC'
      ? audioEnabled && rtcClient?.hasAudioTrack()
        ? 'RTC UDP + Opus'
        : 'RTC UDP'
      : activeCodecLabel === 'H264'
        ? 'WS H264'
        : 'WS JPG';

  const formatFileSize = (bytes: number): string => {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  };

  const updateTelemetryText = () => {
    const transport = getTransportName();
    const battText =
      pcBattPct <= 100 ? ` · Bat ${pcBattPct}%${pcCharging ? '⚡' : ''}` : '';
    const pcBadge = pcCpuPct >= 0 ? ` · CPU ${pcCpuPct}%${battText}` : '';
    sheetMeta.textContent = `v${APP_VERSION} · ${transport} · ${lastRttMs} ms · ${formatTotalMb(rxBytesTotal)}${pcBadge}`;
    if (hudEnabled) {
      const dims = streamW > 0 && streamH > 0 ? `${streamW}×${streamH}` : '--';
      const mbps = (rxKbps / 1000).toFixed(2);
      const pcLine =
        pcCpuPct >= 0
          ? `PC: CPU ${pcCpuPct}% · RAM ${pcRamPct}%${pcBattPct <= 100 ? ` · Bat ${pcBattPct}%${pcCharging ? '⚡' : ''}` : ''}`
          : 'PC: Menunggu telemetri...';
      hudOverlay.textContent = isVideoPaused()
        ? `v${APP_VERSION} · Video dijeda\n${pcLine}`
        : `v${APP_VERSION} · ${transport} · ${dims}\n${currentFps} FPS · ${mbps} Mbps · BWE ${hostBweScale}% · ${lastRttMs} ms · ${lastLossPct.toFixed(1)}% loss\nBlt ${hostBltMs.toFixed(1)} · QSV ${hostEncMs.toFixed(1)} · JBuf ${lastJitterMs.toFixed(0)} · Dec ${lastDecodeMs.toFixed(1)} ms · Drop ${lastDroppedFrames}\n${pcLine}`;
    }
  };

  const syncStreamState = () => {
    const preset = PRESETS[qualityMode];
    renderer.setMaxBackingWidth(preset.maxBackingW);
    const paused = isVideoPaused();
    const targetFps = paused ? 0 : preset.fps;
    if (paused) {
      glRenderer.setPaused(true);
      try {
        videoEl.pause();
      } catch {}
    } else {
      glRenderer.setPaused(false);
      if (videoEl.srcObject) {
        void videoEl.play().catch(() => {});
      }
    }
    sendControlBinary(encodeStreamConfig(preset.quality, targetFps));
    updateTelemetryText();
  };

  const renderer = new ScreenRenderer(
    canvas,
    cursorEl,
    (fps, w, h) => {
      if (rtcClient && rtcClient.isConnected()) return;
      currentFps = fps;
      if (w > 0 && h > 0) {
        streamW = w;
        streamH = h;
      }
      rxKbps = Math.round(rxBytesWindow / 1024);
      rxBytesWindow = 0;
      lastLossPct = 0;
      updateTelemetryText();
    },
    (zoom) => {
      if (zoom > 1.01) {
        btnZoomReset.textContent = `Reset Zoom ${zoom.toFixed(1)}×`;
        btnZoomReset.classList.add('visible');
      } else {
        btnZoomReset.classList.remove('visible');
      }
      fabZoom.textContent = zoom > 1.05 ? `Zoom ${zoom.toFixed(1)}×` : 'Zoom 1×';
      fabZoom.classList.toggle('btn-active', zoom > 1.05);
    }
  );
  renderer.setVideoElement(videoEl);
  renderer.setOverlayElements(glCanvas, cursorCanvas);
  const glRenderer = new WebGLVideoRenderer(glCanvas, (active) => {
    renderer.setGlActive(active);
  });
  glRenderer.setMode(sharpnessMode);
  glRenderer.setVibrance(vibranceEnabled);
  glRenderer.attach(videoEl);

  // Lazy-loaded fallback WebSocket H.264 decoder (never downloaded during WebRTC sessions!)
  let h264Decoder: H264StreamDecoderType | null = null;
  let h264DecoderSupported = false;
  const ensureH264Decoder = async (): Promise<H264StreamDecoderType> => {
    if (h264Decoder) return h264Decoder;
    const mod = await import('./h264Decoder');
    h264DecoderSupported = mod.H264StreamDecoder.isSupported();
    if (!h264Decoder) {
      h264Decoder = new mod.H264StreamDecoder({
        videoEl,
        canvas,
        onFrameRendered: (w, h) => renderer.recordExternalFrame(w, h),
        onFallbackToJpeg: () => {
          activeCodecLabel = 'JPG';
          sendControlBinary(encodeSetCodec(0));
          updateTelemetryText();
        },
        onRequestKeyframe: () => {
          sendControlBinary(encodeRequestKeyframe());
        },
      });
    }
    return h264Decoder;
  };

  let rippleTimer: number | null = null;
  const showTapRipple = (clientX: number, clientY: number, kind: 'left' | 'right') => {
    const rect = screenPane.getBoundingClientRect();
    touchRippleEl.style.left = `${clientX - rect.left}px`;
    touchRippleEl.style.top = `${clientY - rect.top}px`;
    touchRippleEl.className = kind === 'right' ? 'touch-ripple right' : 'touch-ripple';
    // Force animation restart cleanly on the single reused node
    void touchRippleEl.offsetWidth;
    touchRippleEl.classList.add('pop');
    if (rippleTimer !== null) clearTimeout(rippleTimer);
    rippleTimer = window.setTimeout(() => {
      rippleTimer = null;
      touchRippleEl.classList.remove('pop');
    }, 240);
  };

  const pad = new TouchpadController({
    surface: padSurface,
    screenPane,
    renderer,
    sendBinary,
    deltaEl: null,
    minMoveIntervalMs: isTailscaleHost(window.location.hostname) ? 16 : 10,
    directTouch,
    onHaptic: haptic,
    onTapFeedback: showTapRipple,
  });
  pad.setSensitivity(initialSens);

  const keyboard = new KeyboardController({
    dock: document.getElementById('kb-dock')!,
    sendBinary,
    onToggleState: (open) => {
      btnKb.classList.toggle('btn-active', open);
    },
  });

  const syncQualityCards = () => {
    settingsSheet.querySelectorAll<HTMLButtonElement>('[data-quality]').forEach((btn) => {
      btn.classList.toggle('btn-invert', btn.dataset.quality === qualityMode);
    });
  };
  const syncSmoothCards = () => {
    settingsSheet.querySelectorAll<HTMLButtonElement>('[data-smooth]').forEach((btn) => {
      btn.classList.toggle('btn-invert', btn.dataset.smooth === smoothMode);
    });
  };
  const syncSharpnessCards = () => {
    settingsSheet.querySelectorAll<HTMLButtonElement>('[data-sharpness]').forEach((btn) => {
      btn.classList.toggle('btn-invert', btn.dataset.sharpness === sharpnessMode);
    });
  };
  const isFullscreenOrLandscape = () =>
    Boolean(document.fullscreenElement || landscapeMq?.matches);

  const isEffectiveDirectTouch = () =>
    isFullscreenOrLandscape() ? (fsModeOverride !== null ? fsModeOverride : true) : directTouch;

  const syncTouchModeUi = () => {
    modeRelBtn.classList.toggle('btn-invert', !directTouch);
    modeAbsBtn.classList.toggle('btn-invert', directTouch);
    touchModeDesc.textContent = directTouch
      ? 'Seperti HP: ketuk = klik, geser 1 jari = scroll, tahan = klik kanan, ketuk-tahan-geser = drag, bebas salah zoom.'
      : 'Geser jari seperti touchpad dengan kursor tampil. 2 jari searah = scroll, cubit jauh = zoom.';
  };

  const applyTouchMode = () => {
    const eff = isEffectiveDirectTouch();
    pad.setDirectTouch(eff);
    renderer.setCursorHidden(eff);
    fabTouchMode.textContent = eff ? 'Mode: Sentuh' : 'Mode: Kursor';
    fabTouchMode.classList.toggle('btn-active', eff);
    syncTouchModeUi();
  };

  syncQualityCards();
  syncSmoothCards();
  syncSharpnessCards();
  applyTouchMode();

  statusChip.addEventListener('click', () => {
    const info = isVideoPaused()
      ? `${statusText.textContent} · ${getTransportName()} · Video dijeda`
      : `${statusText.textContent} · ${getTransportName()} · ${currentFps} FPS · ${lastRttMs} ms`;
    showToast(info);
  });

  btnMenu.addEventListener('click', () => openSheet(settingsSheet));
  document.getElementById('btn-settings-close')?.addEventListener('click', closeAllSheets);
  document.getElementById('btn-audio-close')?.addEventListener('click', closeAllSheets);
  document.getElementById('btn-clip-close')?.addEventListener('click', closeAllSheets);
  document.getElementById('btn-files-close')?.addEventListener('click', closeAllSheets);

  const loadFilesList = async () => {
    filesStatusEl.textContent = '';
    fileListEl.innerHTML = '<div class="sheet-desc">Memuat daftar file...</div>';
    try {
      const res = await fetch(`/api/files/list?token=${encodeURIComponent(activeSecret)}`);
      if (!res.ok) {
        fileListEl.innerHTML = `<div class="sheet-desc">Gagal memuat (${res.status}).</div>`;
        return;
      }
      const data = (await res.json()) as {
        ok?: boolean;
        dir?: string;
        files?: { name: string; size: number; modified_ms: number }[];
      };
      if (data.dir) filesDirEl.textContent = data.dir;
      const list = data.files ?? [];
      if (list.length === 0) {
        fileListEl.innerHTML = '<div class="sheet-desc">Folder masih kosong. Kirim file dari HP di atas.</div>';
        return;
      }
      fileListEl.innerHTML = '';
      for (const item of list) {
        const row = document.createElement('div');
        row.className = 'file-item';
        const info = document.createElement('div');
        info.className = 'file-info';
        const nameEl = document.createElement('div');
        nameEl.className = 'file-name';
        nameEl.textContent = item.name;
        const metaEl = document.createElement('div');
        metaEl.className = 'file-meta mono';
        metaEl.textContent = formatFileSize(item.size);
        info.appendChild(nameEl);
        info.appendChild(metaEl);

        const dlBtn = document.createElement('a');
        dlBtn.className = 'btn btn-xs';
        dlBtn.textContent = 'Unduh';
        dlBtn.href = `/api/files/download?name=${encodeURIComponent(item.name)}`;
        dlBtn.setAttribute('download', item.name);

        row.appendChild(info);
        row.appendChild(dlBtn);
        fileListEl.appendChild(row);
      }
    } catch {
      fileListEl.innerHTML = '<div class="sheet-desc">Koneksi ke laptop gagal.</div>';
    }
  };

  const openFilesSheet = () => {
    openSheet(filesSheet);
    void loadFilesList();
  };
  document.getElementById('sc-files')?.addEventListener('click', openFilesSheet);
  document.getElementById('btn-files-menu')?.addEventListener('click', openFilesSheet);
  document.getElementById('fab-files')?.addEventListener('click', openFilesSheet);
  document.getElementById('btn-files-refresh')?.addEventListener('click', () => void loadFilesList());
  document.getElementById('btn-file-upload')?.addEventListener('click', () => {
    fileUploadInput.value = '';
    fileUploadInput.click();
  });
  fileUploadInput.addEventListener('change', async () => {
    const files = Array.from(fileUploadInput.files ?? []);
    if (files.length === 0) return;
    let okCount = 0;
    for (const f of files) {
      if (f.size > 100 * 1024 * 1024) {
        filesStatusEl.textContent = `${f.name} melebihi batas 100 MB.`;
        continue;
      }
      filesStatusEl.textContent = `Mengirim ${f.name} (${formatFileSize(f.size)})...`;
      try {
        const res = await fetch(
          `/api/files/upload?token=${encodeURIComponent(activeSecret)}&name=${encodeURIComponent(f.name)}`,
          {
            method: 'POST',
            headers: { 'Content-Type': 'application/octet-stream' },
            body: f,
          }
        );
        if (res.ok) okCount++;
        else if (res.status === 401) filesStatusEl.textContent = 'Sesi berakhir (401) — muat ulang halaman.';
        else filesStatusEl.textContent = `Gagal kirim ${f.name} (${res.status}).`;
      } catch {
        filesStatusEl.textContent = `Koneksi putus saat kirim ${f.name}.`;
      }
    }
    if (okCount > 0) {
      haptic(12);
      filesStatusEl.textContent = `${okCount} file tersimpan di folder laptop.`;
      showToast(`${okCount} file terkirim ke laptop`);
      void loadFilesList();
    }
  });

  document.getElementById('fab-rew')?.addEventListener('click', () => sendCombo([0x4a], 'Mundur 10 detik'));
  document.getElementById('fab-play')?.addEventListener('click', () => sendCombo([0xb3], 'Play / Pause'));
  document.getElementById('fab-fwd')?.addEventListener('click', () => sendCombo([0x4c], 'Maju 10 detik'));
  document.getElementById('fab-vdown')?.addEventListener('click', () => sendCombo([0xae], 'Volume turun'));
  document.getElementById('fab-vup')?.addEventListener('click', () => sendCombo([0xaf], 'Volume naik'));
  document.getElementById('fab-vidfs')?.addEventListener('click', () => sendCombo([0x46], 'Fullscreen video (F)'));
  document.getElementById('fab-tab-prev')?.addEventListener('click', () => sendCombo([0x11, 0x10, 0x09], 'Tab sebelumnya'));
  document.getElementById('fab-tab-next')?.addEventListener('click', () => sendCombo([0x11, 0x09], 'Tab berikutnya'));

  document.getElementById('fab-menu')?.addEventListener('click', () => openSheet(settingsSheet));
  document.getElementById('fab-kb')?.addEventListener('click', () => {
    setFabExpanded(false);
    keyboard.toggleOpenAndFocus();
  });
  document.getElementById('fab-audio')?.addEventListener('click', () => {
    openSheet(audioSheet);
    void loadAudioDevices();
  });
  document.getElementById('fab-exit')?.addEventListener('click', async () => {
    setFabExpanded(false);
    if (document.fullscreenElement) {
      try {
        await document.exitFullscreen();
      } catch {}
    } else {
      showToast('Putar HP ke vertikal untuk kembali ke mode Split');
    }
  });

  btnZoomReset.addEventListener('click', () => {
    renderer.setTransform(1, 0, 0);
    showToast('Zoom direset ke normal');
  });

  document.querySelectorAll<HTMLButtonElement>('[data-layout]').forEach((btn) => {
    btn.addEventListener('click', () => {
      layout = (btn.dataset.layout as LayoutMode) || 'split';
      workspace.className = `workspace mode-${layout}`;
      document
        .querySelectorAll<HTMLButtonElement>('[data-layout]')
        .forEach((b) => b.classList.toggle('btn-invert', b === btn));
      syncStreamState();
    });
  });

  document.getElementById('btn-lclk')?.addEventListener('click', () => {
    haptic(6);
    sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
    sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
  });
  document.getElementById('btn-rclk')?.addEventListener('click', () => {
    haptic(10);
    sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.DOWN));
    sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.UP));
  });
  btnDrag.addEventListener('click', () => {
    dragLocked = !dragLocked;
    haptic(10);
    btnDrag.classList.toggle('btn-active', dragLocked);
    btnDrag.textContent = dragLocked ? 'Lepas' : 'Tahan';
    sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, dragLocked ? ACTION.DOWN : ACTION.UP));
    showToast(dragLocked ? 'Mode tahan aktif — geser untuk drag' : 'Tombol dilepas');
  });
  btnKb.addEventListener('click', () => {
    keyboard.toggleOpenAndFocus();
  });

  settingsSheet.querySelectorAll<HTMLButtonElement>('[data-quality]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const next = btn.dataset.quality as QualityPreset;
      if (next !== 'ultra' && next !== 'eco' && next !== 'norm' && next !== 'hd') return;
      qualityMode = next;
      try {
        localStorage.setItem(QUALITY_KEY, qualityMode);
      } catch {}
      syncQualityCards();
      syncStreamState();
      showToast(`Kualitas: ${PRESETS[qualityMode].label}`);
    });
  });

  settingsSheet.querySelectorAll<HTMLButtonElement>('[data-smooth]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const next = btn.dataset.smooth as SmoothMode;
      if (next !== 'smooth' && next !== 'responsive') return;
      smoothMode = next;
      try {
        localStorage.setItem(SMOOTH_MODE_KEY, smoothMode);
      } catch {}
      syncSmoothCards();
      rtcClient?.setSmoothMode(smoothMode);
      showToast(
        smoothMode === 'smooth'
          ? 'Prioritas layar: Halus / Film'
          : 'Prioritas layar: Responsif / Kerja'
      );
    });
  });

  settingsSheet.querySelectorAll<HTMLButtonElement>('[data-sharpness]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const next = btn.dataset.sharpness as SharpnessMode;
      if (next !== 'off' && next !== 'soft' && next !== 'crisp') return;
      sharpnessMode = next;
      try {
        localStorage.setItem(SHARPNESS_KEY, sharpnessMode);
      } catch {}
      syncSharpnessCards();
      glRenderer.setMode(sharpnessMode);
      showToast(
        sharpnessMode === 'off'
          ? 'Ketajaman CAS: Mati'
          : sharpnessMode === 'soft'
            ? 'Ketajaman CAS: Halus'
            : 'Ketajaman CAS: Tajam'
      );
    });
  });

  btnVibrance.addEventListener('click', () => {
    vibranceEnabled = !vibranceEnabled;
    saveBoolPref(VIBRANCE_KEY, vibranceEnabled);
    btnVibrance.classList.toggle('btn-active', vibranceEnabled);
    btnVibrance.textContent = `Warna Hidup (Vibrance): ${vibranceEnabled ? 'Aktif' : 'Mati'}`;
    glRenderer.setVibrance(vibranceEnabled);
    showToast(vibranceEnabled ? 'Vibrance diaktifkan' : 'Vibrance dimatikan');
  });

  fabTouchMode.addEventListener('click', () => {
    haptic(8);
    const next = !isEffectiveDirectTouch();
    fsModeOverride = next;
    applyTouchMode();
    showToast(
      next ? 'Layar penuh: Mode Sentuh HP (tanpa kursor)' : 'Layar penuh: Mode Kursor'
    );
  });

  fabZoom.addEventListener('click', () => {
    haptic(8);
    if (renderer.getZoom() > 1.05) {
      renderer.setTransform(1, 0, 0);
      showToast('Zoom normal 1×');
    } else {
      renderer.setTransform(1.8, 0, 0);
      showToast('Zoom 1.8× (geser 2 jari untuk pindah area)');
    }
  });

  modeRelBtn.addEventListener('click', () => {
    directTouch = false;
    saveBoolPref(DIRECT_TOUCH_KEY, false);
    if (isFullscreenOrLandscape()) fsModeOverride = false;
    applyTouchMode();
    showToast('Kontrol layar: Trackpad');
  });
  modeAbsBtn.addEventListener('click', () => {
    directTouch = true;
    saveBoolPref(DIRECT_TOUCH_KEY, true);
    if (isFullscreenOrLandscape()) fsModeOverride = true;
    applyTouchMode();
    showToast('Kontrol layar: Sentuh HP');
  });

  const applySens = (val: number) => {
    const next = pad.setSensitivity(val);
    initialSens = next;
    saveSensPref(next);
    sensSlider.value = next.toFixed(1);
    sensLabel.textContent = `${next.toFixed(1)}x`;
  };
  sensSlider.addEventListener('input', () => applySens(Number(sensSlider.value)));
  document.getElementById('sens-down')?.addEventListener('click', () => applySens(pad.getSensitivity() - 0.2));
  document.getElementById('sens-up')?.addEventListener('click', () => applySens(pad.getSensitivity() + 0.2));

  btnHud.addEventListener('click', () => {
    hudEnabled = !hudEnabled;
    saveBoolPref(HUD_KEY, hudEnabled);
    hudOverlay.style.display = hudEnabled ? 'block' : 'none';
    btnHud.textContent = `Profiler HUD: ${hudEnabled ? 'Aktif' : 'Mati'}`;
    btnHud.classList.toggle('btn-active', hudEnabled);
    syncRtcStatsActive();
    updateTelemetryText();
  });

  btnShortcutsMenu.addEventListener('click', () => {
    shortcutBarOpen = !shortcutBarOpen;
    saveBoolPref(SHORTCUT_BAR_KEY, shortcutBarOpen);
    shortcutBar.classList.toggle('open', shortcutBarOpen);
    btnShortcutsMenu.textContent = `Tombol Pintas: ${shortcutBarOpen ? 'Aktif' : 'Mati'}`;
    btnShortcutsMenu.classList.toggle('btn-active', shortcutBarOpen);
    closeAllSheets();
    showToast(shortcutBarOpen ? 'Bar tombol pintas ditampilkan' : 'Bar tombol pintas disembunyikan');
  });

  const sendCombo = (vks: number[], label: string) => {
    haptic(8);
    for (const vk of vks) sendBinary(encodeVkKey(vk, ACTION.DOWN));
    for (let i = vks.length - 1; i >= 0; i--) sendBinary(encodeVkKey(vks[i], ACTION.UP));
    showToast(label);
  };
  document.getElementById('sc-alt-tab')?.addEventListener('click', () => sendCombo([0x12, 0x09], 'Pindah aplikasi'));
  document.getElementById('sc-win-d')?.addEventListener('click', () => sendCombo([0x5b, 0x44], 'Tampilkan Desktop'));
  document.getElementById('sc-ctrl-c')?.addEventListener('click', () => sendCombo([0x11, 0x43], 'Salin (Ctrl+C)'));
  document.getElementById('sc-ctrl-v')?.addEventListener('click', () => sendCombo([0x11, 0x56], 'Tempel (Ctrl+V)'));
  document.getElementById('sc-ctrl-z')?.addEventListener('click', () => sendCombo([0x11, 0x5a], 'Undo (Ctrl+Z)'));
  document.getElementById('sc-esc')?.addEventListener('click', () => sendCombo([0x1b], 'Esc'));
  document.getElementById('sc-play')?.addEventListener('click', () => sendCombo([0xb3], 'Play / Pause'));
  document.getElementById('sc-vol-down')?.addEventListener('click', () => sendCombo([0xae], 'Volume turun'));
  document.getElementById('sc-vol-up')?.addEventListener('click', () => sendCombo([0xaf], 'Volume naik'));
  document.getElementById('sc-mute')?.addEventListener('click', () => sendCombo([0xad], 'Mute / Unmute'));
  document.getElementById('sc-task')?.addEventListener('click', () => sendCombo([0x11, 0x10, 0x1b], 'Task Manager'));
  document.getElementById('sc-lock')?.addEventListener('click', async () => {
    haptic(16);
    if (!window.confirm('Kunci layar laptop (Lock Screen)?')) return;
    try {
      await fetch(`/api/system/lock?token=${encodeURIComponent(activeSecret)}`, { method: 'POST' });
      showToast('Layar laptop dikunci');
    } catch {}
  });

  const openClipModal = () => {
    clipStatus.textContent = '';
    openSheet(clipModal);
  };
  document.getElementById('sc-clip')?.addEventListener('click', openClipModal);
  document.getElementById('btn-clip-menu')?.addEventListener('click', openClipModal);

  const sendClipboardToPc = async (paste: boolean) => {
    let text = clipText.value;
    if (!text && paste && navigator.clipboard?.readText) {
      try {
        text = await navigator.clipboard.readText();
        if (text) clipText.value = text;
      } catch {}
    }
    if (!text) {
      clipStatus.textContent = 'Masukkan teks terlebih dahulu.';
      return;
    }
    clipStatus.textContent = paste ? 'Mengirim & menempel ke laptop...' : 'Menyalin ke laptop...';
    try {
      const url = `/api/clipboard?token=${encodeURIComponent(activeSecret)}${paste ? '&paste=1' : ''}`;
      const res = await fetch(url, {
        method: 'POST',
        headers: { 'Content-Type': 'text/plain; charset=utf-8' },
        body: text,
      });
      if (res.ok) {
        haptic(12);
        clipStatus.textContent = paste ? 'Berhasil dikirim & ditempel.' : 'Berhasil disalin ke clipboard laptop.';
        showToast(paste ? 'Teks ditempel di laptop' : 'Disalin ke clipboard laptop');
      } else {
        clipStatus.textContent = `Gagal (${res.status}).`;
      }
    } catch {
      clipStatus.textContent = 'Koneksi ke laptop gagal.';
    }
  };
  document.getElementById('btn-clip-paste')?.addEventListener('click', () => void sendClipboardToPc(true));
  document.getElementById('btn-clip-send')?.addEventListener('click', () => void sendClipboardToPc(false));
  document.getElementById('btn-clip-pull')?.addEventListener('click', async () => {
    clipStatus.textContent = 'Membaca clipboard laptop...';
    try {
      const res = await fetch(`/api/clipboard?token=${encodeURIComponent(activeSecret)}`);
      if (!res.ok) {
        clipStatus.textContent = `Gagal (${res.status}).`;
        return;
      }
      const data = (await res.json()) as { ok?: boolean; text?: string };
      const text = data.text ?? '';
      clipText.value = text;
      let copied = false;
      if (text && navigator.clipboard?.writeText) {
        try {
          await navigator.clipboard.writeText(text);
          copied = true;
        } catch {}
      }
      if (!copied && text) {
        try {
          clipText.focus();
          clipText.select();
          copied = document.execCommand('copy');
        } catch {}
      }
      haptic(12);
      clipStatus.textContent = text
        ? copied
          ? 'Berhasil diambil & disalin ke HP.'
          : 'Berhasil diambil (salin manual dari kotak).'
        : 'Clipboard laptop sedang kosong.';
    } catch {
      clipStatus.textContent = 'Koneksi ke laptop gagal.';
    }
  });

  const closeAudioSocket = () => {
    if (audioReconnectTimer) {
      clearTimeout(audioReconnectTimer);
      audioReconnectTimer = null;
    }
    const old = audioWs;
    audioWs = null;
    try {
      old?.close(1000, 'audio_off');
    } catch {}
  };

  const openAudioSocket = () => {
    if (loggedOut || !audioEnabled) return;
    if (
      audioWs &&
      (audioWs.readyState === WebSocket.OPEN || audioWs.readyState === WebSocket.CONNECTING)
    ) {
      return;
    }
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${proto}//${window.location.host}/ws-audio?token=${encodeURIComponent(activeSecret)}&device_id=${encodeURIComponent(deviceId)}`;
    const aSocket = new WebSocket(url);
    aSocket.binaryType = 'arraybuffer';
    audioWs = aSocket;

    aSocket.onopen = () => {
      if (audioWs !== aSocket) return;
      void ensureAudioPlayer().then((ap) => {
        ap.setWanMode(isTailscaleHost(window.location.hostname) || lastRttMs > 45);
        ap.resetBuffer();
      });
      if (audioEnabled) aSocket.send(encodeAudioConfig(true));
    };
    aSocket.onmessage = (ev) => {
      if (audioWs !== aSocket || loggedOut) return;
      if (!(ev.data instanceof ArrayBuffer)) return;
      rxBytesWindow += ev.data.byteLength;
      rxBytesTotal += ev.data.byteLength;
      const pkt = decodeHostPacket(ev.data);
      if (pkt && pkt.type === 'audio' && audioPlayer) {
        audioPlayer.pushPcm(pkt.pcm, pkt.sampleRate);
      }
    };
    aSocket.onclose = () => {
      if (audioWs === aSocket) audioWs = null;
      if (audioEnabled && !loggedOut) {
        if (audioReconnectTimer) clearTimeout(audioReconnectTimer);
        audioReconnectTimer = window.setTimeout(() => {
          audioReconnectTimer = null;
          openAudioSocket();
        }, 1000);
      }
    };
  };

  type AudioDeviceItem = { id: string; name: string; is_default: boolean };
  type AudioDevicesPayload = {
    phone_active: boolean;
    mute_laptop: boolean;
    devices: AudioDeviceItem[];
    error?: string;
  };

  const syncAudioButtons = () => {
    btnAudio.classList.toggle('btn-active', audioEnabled);
    btnAudio.textContent = audioEnabled ? 'Suara: HP' : 'Suara';
    btnAudPhone.classList.toggle('btn-active', audioEnabled);
    btnAudPhone.textContent = audioEnabled ? 'Suara di HP: Aktif' : 'Putar Suara di HP';
    btnAudMute.classList.toggle('btn-accent', muteLaptop);
    btnAudMute.textContent = muteLaptop ? 'Laptop Dibisukan' : 'Bisukan Laptop';
  };

  const renderAudioDevices = (data: AudioDevicesPayload) => {
    muteLaptop = Boolean(data.mute_laptop);
    syncAudioButtons();
    audioDeviceList.innerHTML = '';
    if (data.error) {
      const errEl = document.createElement('div');
      errEl.className = 'sheet-desc';
      errEl.style.color = '#ff3b00';
      errEl.textContent = data.error;
      audioDeviceList.appendChild(errEl);
    }
    if (!data.devices || data.devices.length === 0) {
      const empty = document.createElement('div');
      empty.className = 'sheet-desc';
      empty.textContent = 'Tidak ada speaker laptop yang terdeteksi.';
      audioDeviceList.appendChild(empty);
      return;
    }
    for (const dev of data.devices) {
      const btn = document.createElement('button');
      const isSelected = !audioEnabled && dev.is_default;
      btn.type = 'button';
      btn.className = `btn audio-dev-btn ${isSelected ? 'btn-invert' : ''}`;
      btn.textContent = `${dev.is_default ? '● ' : ''}${dev.name}`;
      btn.addEventListener('click', () => {
        void selectAudioTarget(dev.id);
        showToast(`Suara → ${dev.name}`);
      });
      audioDeviceList.appendChild(btn);
    }
  };

  const loadAudioDevices = async () => {
    try {
      const res = await fetch(`/api/audio/devices?token=${encodeURIComponent(activeSecret)}`);
      if (!res.ok) return;
      renderAudioDevices((await res.json()) as AudioDevicesPayload);
    } catch {}
  };

  const selectAudioTarget = async (target: string, nextMute?: boolean) => {
    if (target === 'phone') {
      audioEnabled = true;
      if (rtcClient && rtcClient.isConnected() && rtcClient.hasAudioTrack()) {
        closeAudioSocket();
        audioPlayer?.stop();
        await rtcClient.setAudioEnabled(true);
      } else {
        const ap = await ensureAudioPlayer();
        ap.setWanMode(isTailscaleHost(window.location.hostname) || lastRttMs > 45);
        ap.setLipSyncOffsetMs(lipSyncMs);
        await ap.start();
        openAudioSocket();
      }
    } else {
      audioEnabled = false;
      if (target !== '') muteLaptop = false;
      closeAudioSocket();
      audioPlayer?.stop();
      void rtcClient?.setAudioEnabled(false);
      sendControlBinary(encodeAudioConfig(false));
    }
    syncAudioButtons();
    updateTelemetryText();
    try {
      const params = new URLSearchParams({ token: activeSecret, target });
      if (typeof nextMute === 'boolean') params.set('mute_laptop', nextMute ? '1' : '0');
      const res = await fetch(`/api/audio/select?${params.toString()}`, { method: 'POST' });
      if (res.ok) renderAudioDevices((await res.json()) as AudioDevicesPayload);
    } catch {}
  };

  btnAudio.addEventListener('click', () => {
    openSheet(audioSheet);
    void loadAudioDevices();
  });
  document.getElementById('btn-aud-refresh')?.addEventListener('click', () => void loadAudioDevices());
  btnAudPhone.addEventListener('click', () => {
    if (audioEnabled) {
      void selectAudioTarget('laptop', false);
      showToast('Suara dikembalikan ke laptop');
    } else {
      void selectAudioTarget('phone', muteLaptop);
      showToast('Suara diputar di HP');
    }
  });
  btnAudMute.addEventListener('click', () => {
    const nextMute = !muteLaptop;
    muteLaptop = nextMute;
    syncAudioButtons();
    void selectAudioTarget(audioEnabled ? 'phone' : '', nextMute);
    showToast(nextMute ? 'Speaker laptop dibisukan' : 'Speaker laptop diaktifkan');
  });

  const applyLipSync = (nextMs: number) => {
    lipSyncMs = Math.max(-100, Math.min(100, Math.round(nextMs)));
    audLipSyncSlider.value = String(lipSyncMs);
    audLipSyncLabel.textContent =
      lipSyncMs === 0
        ? '0 ms (Normal)'
        : lipSyncMs > 0
          ? `+${lipSyncMs} ms (Tunda Suara)`
          : `${lipSyncMs} ms (Tunda Video)`;
    try {
      localStorage.setItem(LIP_SYNC_KEY, String(lipSyncMs));
    } catch {}
    rtcClient?.setLipSyncMs(lipSyncMs);
    audioPlayer?.setLipSyncOffsetMs(lipSyncMs);
  };
  applyLipSync(lipSyncMs);
  audLipSyncSlider.addEventListener('input', () => {
    applyLipSync(Number(audLipSyncSlider.value));
  });
  btnLipSyncReset.addEventListener('click', () => {
    applyLipSync(0);
    showToast('Lip-Sync direset ke 0 ms');
  });

  const onFullscreenChange = () => {
    const inFs = Boolean(document.fullscreenElement);
    shell.classList.toggle('is-fullscreen', inFs);
    btnFs.textContent = inFs ? 'Keluar Layar Penuh' : 'Layar Penuh';
    if (!inFs) {
      if (!landscapeMq?.matches) fsModeOverride = null;
      const ori = (screen as unknown as { orientation?: { unlock?: () => void } }).orientation;
      try {
        ori?.unlock?.();
      } catch {}
    }
    applyTouchMode();
  };
  const onLandscapeChange = () => {
    if (!isFullscreenOrLandscape()) fsModeOverride = null;
    applyTouchMode();
  };
  document.addEventListener('fullscreenchange', onFullscreenChange);
  landscapeMq?.addEventListener('change', onLandscapeChange);
  btnFs.addEventListener('click', async () => {
    closeAllSheets();
    const ori = (
      screen as unknown as {
        orientation?: { lock?: (m: string) => Promise<void>; unlock?: () => void };
      }
    ).orientation;
    try {
      if (document.fullscreenElement) {
        ori?.unlock?.();
        await document.exitFullscreen();
      } else {
        await document.documentElement.requestFullscreen();
        try {
          await ori?.lock?.('landscape');
        } catch {}
      }
    } catch {}
  });

  btnTheme.addEventListener('click', () => {
    theme = theme === 'light' ? 'dark' : 'light';
    document.documentElement.setAttribute('data-theme', theme);
    try {
      localStorage.setItem(THEME_KEY, theme);
    } catch {}
    btnTheme.textContent = theme === 'light' ? 'Tema Gelap' : 'Tema Terang';
  });

  const acquireWakeLock = async () => {
    if (!('wakeLock' in navigator) || document.visibilityState !== 'visible') return;
    try {
      wakeLock = await navigator.wakeLock.request('screen');
    } catch {}
  };
  const reconnectImmediately = () => {
    if (loggedOut || document.hidden || isConnecting) return;
    if (rtcClient && rtcClient.isConnected()) return;
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
    void connect();
  };
  const onVisibilityChange = () => {
    if (loggedOut) return;
    if (document.visibilityState === 'visible') {
      void acquireWakeLock();
      reconnectImmediately();
      const ts = Math.floor(performance.now()) >>> 0;
      if (rtcClient && rtcClient.isControlOpen()) {
        rtcClient.sendControl(encodeRttPing(ts, lastRttMs));
      } else if (ws && ws.readyState === WebSocket.OPEN) {
        ws.send(encodeRttPing(ts, lastRttMs));
      }
    }
    syncStreamState();
  };
  const onPageShow = (ev: PageTransitionEvent) => {
    if (ev.persisted || !isConnecting) reconnectImmediately();
  };

  const resetDragLock = () => {
    if (!dragLocked) return;
    dragLocked = false;
    btnDrag.classList.remove('btn-active');
    btnDrag.textContent = 'Tahan';
  };

  let netProbeInFlight = false;
  const forceSeamlessReconnect = () => {
    if (loggedOut || document.hidden) return;
    if (pingTimer) {
      clearInterval(pingTimer);
      pingTimer = null;
    }
    resetDragLock();
    health.reset(netConn?.type ?? '');
    const oldRtc = rtcClient;
    rtcClient = null;
    oldRtc?.destroy();
    const oldWs = ws;
    ws = null;
    try {
      oldWs?.close();
    } catch {}
    const oldInput = inputWs;
    inputWs = null;
    if (inputReconnectTimer) {
      clearTimeout(inputReconnectTimer);
      inputReconnectTimer = null;
    }
    try {
      oldInput?.close();
    } catch {}
    isConnecting = false;
    reconnectDelayMs = 300;
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    reconnectTimer = window.setTimeout(() => {
      reconnectTimer = null;
      void connect();
    }, 350);
  };
  const onNetworkChange = () => {
    if (loggedOut || document.hidden) return;
    const hasActive = Boolean(
      (rtcClient && rtcClient.isConnected()) || (ws && ws.readyState === WebSocket.OPEN)
    );
    if (!hasActive) {
      reconnectImmediately();
      return;
    }
    if (!health.shouldProbeOnNetworkChange(netConn?.type ?? '')) {
      return;
    }
    if (netProbeInFlight) return;
    netProbeInFlight = true;
    const ac = new AbortController();
    const timer = window.setTimeout(() => ac.abort(), 5000);
    fetch(
      `/api/check?token=${encodeURIComponent(activeSecret)}&device_id=${encodeURIComponent(deviceId)}`,
      { signal: ac.signal }
    )
      .then((res) => {
        if (res.status === 401 || res.status === 403) {
          forceSeamlessReconnect();
        } else if (res.ok) {
          health.recordNetProbeResult(true, performance.now());
        } else if (health.recordNetProbeResult(false, performance.now())) {
          forceSeamlessReconnect();
        }
      })
      .catch(() => {
        if (health.recordNetProbeResult(false, performance.now())) {
          forceSeamlessReconnect();
        }
      })
      .finally(() => {
        clearTimeout(timer);
        netProbeInFlight = false;
      });
  };
  const onOnline = () => {
    if (loggedOut || document.hidden) return;
    const hasActive = Boolean(
      (rtcClient && rtcClient.isConnected()) || (ws && ws.readyState === WebSocket.OPEN)
    );
    if (!hasActive) reconnectImmediately();
  };
  void acquireWakeLock();
  document.addEventListener('visibilitychange', onVisibilityChange);
  window.addEventListener('pageshow', onPageShow);
  window.addEventListener('online', onOnline);
  netConn?.addEventListener('change', onNetworkChange);

  const onAudioUnlockPointerDown = () => {
    audioUnlockBound = false;
    void rtcClient?.resumeAudio();
  };
  const scheduleAudioAutoplayRecovery = () => {
    showToast('Ketuk layar untuk lanjutkan suara HP');
    if (!audioUnlockBound) {
      audioUnlockBound = true;
      window.addEventListener('pointerdown', onAudioUnlockPointerDown, { once: true });
    }
  };

  const cleanup = () => {
    loggedOut = true;
    connectGen++;
    isConnecting = false;
    if (audioUnlockBound) {
      audioUnlockBound = false;
      window.removeEventListener('pointerdown', onAudioUnlockPointerDown);
    }
    if (pingTimer) {
      clearInterval(pingTimer);
      pingTimer = null;
    }
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    if (inputReconnectTimer) {
      clearTimeout(inputReconnectTimer);
      inputReconnectTimer = null;
    }
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = null;
    }
    if (fabHideTimer) {
      clearTimeout(fabHideTimer);
      fabHideTimer = null;
    }
    if (rippleTimer !== null) {
      clearTimeout(rippleTimer);
      rippleTimer = null;
    }
    closeAudioSocket();
    document.removeEventListener('visibilitychange', onVisibilityChange);
    document.removeEventListener('fullscreenchange', onFullscreenChange);
    landscapeMq?.removeEventListener('change', onLandscapeChange);
    window.removeEventListener('pageshow', onPageShow);
    window.removeEventListener('online', onOnline);
    netConn?.removeEventListener('change', onNetworkChange);
    glRenderer.destroy();
    renderer.destroy();
    h264Decoder?.destroy();
    audioPlayer?.destroy();
    pad.destroy();
    keyboard.destroy();
    try {
      void wakeLock?.release();
    } catch {}
    const oldRtc = rtcClient;
    rtcClient = null;
    oldRtc?.destroy();
    const old = ws;
    ws = null;
    try {
      old?.close(1000, 'logout');
    } catch {}
    const oldInput = inputWs;
    inputWs = null;
    try {
      oldInput?.close(1000, 'logout');
    } catch {}
  };

  document.getElementById('btn-logout')?.addEventListener('click', () => {
    if (audioEnabled || muteLaptop) {
      sendControlBinary(encodeAudioConfig(false));
    }
    cleanup();
    saveSecret('');
    resetDeviceId();
    void clearCookieAuth().then(() => renderTokenGate());
  });

  const connect = async () => {
    if (loggedOut || isConnecting) return;
    if (rtcClient && rtcClient.isConnected()) return;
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
          if (fallback && fallback !== activeSecret) {
            activeSecret = fallback;
            isConnecting = false;
            void connect();
            return;
          }
          if (activeSecret !== '') {
            // Try one cookie-only probe (HttpOnly rl_auth) if an old URL PIN failed.
            activeSecret = '';
            isConnecting = false;
            void connect();
            return;
          }
        }
        isConnecting = false;
        cleanup();
        saveSecret('');
        await clearCookieAuth();
        renderTokenGate('PIN salah — cek 6-digit PIN yang tampil di laptop.');
        return;
      }
      if (res.status === 403) {
        isConnecting = false;
        cleanup();
        renderTokenGate('Akses ditolak di laptop.');
        return;
      }
      if (res.status === 409) {
        setStatus('conn', 'Terpakai');
        screenBadge.style.display = 'block';
        screenBadge.textContent = 'Laptop sedang dikontrol oleh perangkat lain.';
        scheduleReconnect(3000);
        return;
      }
      if (res.status === 202) {
        try {
          const data = (await res.json()) as { req_id?: string; device_id?: string };
          if (data.req_id) reqId = data.req_id;
          if (data.device_id && /^[a-zA-Z0-9_-]{8,64}$/.test(data.device_id)) {
            deviceId = data.device_id;
            try {
              localStorage.setItem(DEVICE_ID_KEY, data.device_id);
            } catch {}
          }
        } catch {}
        setStatus('conn', 'Menunggu');
        screenBadge.style.display = 'block';
        screenBadge.textContent = 'Menunggu persetujuan di layar laptop...';
        scheduleReconnect(1200);
        return;
      }
      if (res.ok) {
        try {
          const data = (await res.json()) as { token?: string; device_id?: string };
          if (data.device_id && /^[a-zA-Z0-9_-]{8,64}$/.test(data.device_id)) {
            deviceId = data.device_id;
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
      setStatus('off', 'Terputus');
      scheduleReconnect(1500);
      return;
    }

    if (loggedOut || myGen !== connectGen) {
      isConnecting = false;
      return;
    }

    const oldRtcPrev = rtcClient;
    rtcClient = null;
    oldRtcPrev?.destroy();
    const prev = ws;
    ws = null;
    try {
      prev?.close();
    } catch {}
    const prevInput = inputWs;
    inputWs = null;
    if (inputReconnectTimer) {
      clearTimeout(inputReconnectTimer);
      inputReconnectTimer = null;
    }
    try {
      prevInput?.close();
    } catch {}

    const openWebSocketFallback = () => {
      if (loggedOut || myGen !== connectGen) {
        isConnecting = false;
        return;
      }
      if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
        return;
      }

      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const wsUrl = `${proto}//${window.location.host}/ws?token=${encodeURIComponent(activeSecret)}&req_id=${encodeURIComponent(reqId)}&device=${encodeURIComponent(deviceLabel)}&device_id=${encodeURIComponent(deviceId)}`;
      const inputWsUrl = `${proto}//${window.location.host}/ws-input?token=${encodeURIComponent(activeSecret)}&device=${encodeURIComponent(deviceLabel)}&device_id=${encodeURIComponent(deviceId)}`;
      const socket = new WebSocket(wsUrl);
      socket.binaryType = 'arraybuffer';
      ws = socket;

      const openInputSocket = () => {
        if (ws !== socket || loggedOut || myGen !== connectGen) return;
        if (
          inputWs &&
          (inputWs.readyState === WebSocket.OPEN || inputWs.readyState === WebSocket.CONNECTING)
        ) {
          return;
        }
        const iSocket = new WebSocket(inputWsUrl);
        iSocket.binaryType = 'arraybuffer';
        inputWs = iSocket;

        iSocket.onmessage = (ev) => {
          if (inputWs !== iSocket || loggedOut) return;
          if (!(ev.data instanceof ArrayBuffer)) return;
          const pkt = decodeHostPacket(ev.data);
          if (!pkt) return;
          health.markActivity(performance.now());
          if (pkt.type === 'cursor') {
            renderer.updateCursor(pkt.x, pkt.y);
          } else if (pkt.type === 'cursor_shape') {
            renderer.setCursorShape(pkt.width, pkt.height, pkt.hotX, pkt.hotY, pkt.rgba);
          } else if (pkt.type === 'pong') {
            const nowMs = performance.now();
            health.markPong(nowMs);
            lastRttMs = Math.max(1, ((Math.floor(nowMs) >>> 0) - pkt.tsMs) >>> 0);
            pad.setMinMoveInterval(lastRttMs > 45 ? 16 : 10);
            updateTelemetryText();
          }
        };
        iSocket.onclose = () => {
          if (inputWs === iSocket) inputWs = null;
          if (ws === socket && !loggedOut && myGen === connectGen && !document.hidden) {
            if (inputReconnectTimer) clearTimeout(inputReconnectTimer);
            inputReconnectTimer = window.setTimeout(() => {
              inputReconnectTimer = null;
              openInputSocket();
            }, 1200);
          }
        };
      };
      openInputSocket();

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
        health.markConnected(performance.now(), -1);
        setStatus('live', 'Live (WS)');
        if (!hasRenderedFrame) {
          screenBadge.style.display = 'block';
          screenBadge.textContent = 'Memuat tampilan layar laptop...';
        } else {
          screenBadge.style.display = 'none';
        }
        if (socket.readyState === WebSocket.OPEN) {
          void ensureH264Decoder().then(() => {
            if (ws === socket && socket.readyState === WebSocket.OPEN) {
              socket.send(encodeSetCodec(h264DecoderSupported ? 1 : 0));
            }
          });
        }
        syncStreamState();
        if (audioEnabled) {
          void ensureAudioPlayer().then((ap) => {
            ap.setWanMode(isTailscaleHost(window.location.hostname) || lastRttMs > 45);
            ap.resetBuffer();
          });
          openAudioSocket();
        }
        if (socket.readyState === WebSocket.OPEN) {
          socket.send(encodeRttPing(Math.floor(performance.now()) >>> 0, lastRttMs));
        }
        if (pingTimer) clearInterval(pingTimer);
        pingTimer = window.setInterval(() => {
          const verdict = health.evaluateTick(
            performance.now(),
            -1,
            document.hidden,
            isVideoPaused()
          );
          if (verdict === 'reconnect') {
            showToast('Koneksi terputus total — menyambung ulang...');
            forceSeamlessReconnect();
            return;
          }
          if (verdict === 'request_keyframe') {
            sendControlBinary(encodeRequestKeyframe());
          }
          const ts = Math.floor(performance.now()) >>> 0;
          if (ws === socket && socket.readyState === WebSocket.OPEN) {
            socket.send(encodeRttPing(ts, lastRttMs));
          }
          if (inputWs && inputWs.readyState === WebSocket.OPEN) {
            inputWs.send(encodeRttPing(ts, lastRttMs));
          }
          if (audioWs && audioWs.readyState === WebSocket.OPEN) {
            audioWs.send(encodeRttPing(ts, lastRttMs));
          }
        }, 2500);
      };

      socket.onmessage = (ev) => {
        if (ws !== socket || loggedOut) return;
        if (!(ev.data instanceof ArrayBuffer)) return;
        health.markActivity(performance.now());
        rxBytesWindow += ev.data.byteLength;
        rxBytesTotal += ev.data.byteLength;

        const pkt = decodeHostPacket(ev.data);
        if (!pkt) return;
        if (pkt.type === 'frame') {
          activeCodecLabel = 'JPG';
          hasRenderedFrame = true;
          screenBadge.style.display = 'none';
          if (!wsFallbackWarned) {
            wsFallbackWarned = true;
            showToast('Mode cadangan (WS) — buka Firewall UDP 8081 untuk WebRTC lebih lancar');
          }
          const ackNow = !renderer.hasBacklog();
          if (ackNow && socket.readyState === WebSocket.OPEN) socket.send(encodeFrameAck());
          const onDecoded = ackNow
            ? undefined
            : () => {
                if (ws === socket && socket.readyState === WebSocket.OPEN) {
                  socket.send(encodeFrameAck());
                }
              };
          renderer.pushFrame(pkt.jpeg, pkt.width, pkt.height, onDecoded);
        } else if (pkt.type === 'patch') {
          activeCodecLabel = 'JPG';
          hasRenderedFrame = true;
          screenBadge.style.display = 'none';
          if (!wsFallbackWarned) {
            wsFallbackWarned = true;
            showToast('Mode cadangan (WS) — buka Firewall UDP 8081 untuk WebRTC lebih lancar');
          }
          const ackNow = !renderer.hasBacklog();
          if (ackNow && socket.readyState === WebSocket.OPEN) socket.send(encodeFrameAck());
          const onDecoded = ackNow
            ? undefined
            : () => {
                if (ws === socket && socket.readyState === WebSocket.OPEN) {
                  socket.send(encodeFrameAck());
                }
              };
          renderer.pushPatch(pkt.jpeg, pkt.x, pkt.y, pkt.w, pkt.h, pkt.fullW, pkt.fullH, onDecoded);
        } else if (pkt.type === 'patch_batch') {
          activeCodecLabel = 'JPG';
          hasRenderedFrame = true;
          screenBadge.style.display = 'none';
          if (!wsFallbackWarned) {
            wsFallbackWarned = true;
            showToast('Mode cadangan (WS) — buka Firewall UDP 8081 untuk WebRTC lebih lancar');
          }
          const ackNow = !renderer.hasBacklog();
          if (ackNow && socket.readyState === WebSocket.OPEN) socket.send(encodeFrameAck());
          const onDecoded = ackNow
            ? undefined
            : () => {
                if (ws === socket && socket.readyState === WebSocket.OPEN) {
                  socket.send(encodeFrameAck());
                }
              };
          renderer.pushPatchBatch(pkt.fullW, pkt.fullH, pkt.patches, onDecoded);
        } else if (pkt.type === 'h264') {
          activeCodecLabel = 'H264';
          hasRenderedFrame = true;
          screenBadge.style.display = 'none';
          if (socket.readyState === WebSocket.OPEN) socket.send(encodeFrameAck());
          void ensureH264Decoder().then((dec) => {
            dec.pushFrame(pkt.data, pkt.isIdr, pkt.tsMs, pkt.width, pkt.height, pkt.desktopW, pkt.desktopH);
          });
        } else if (pkt.type === 'cursor') {
          renderer.updateCursor(pkt.x, pkt.y);
        } else if (pkt.type === 'audio' && audioPlayer) {
          audioPlayer.pushPcm(pkt.pcm, pkt.sampleRate);
        } else if (pkt.type === 'pong') {
          const nowMs = performance.now();
          health.markPong(nowMs);
          lastRttMs = Math.max(1, ((Math.floor(nowMs) >>> 0) - pkt.tsMs) >>> 0);
          pad.setMinMoveInterval(lastRttMs > 45 ? 16 : 10);
          updateTelemetryText();
        }
      };

      socket.onclose = () => {
        if (ws !== socket) return;
        ws = null;
        const oldInput = inputWs;
        inputWs = null;
        if (inputReconnectTimer) {
          clearTimeout(inputReconnectTimer);
          inputReconnectTimer = null;
        }
        if (!(audioEnabled && document.hidden)) {
          closeAudioSocket();
          audioPlayer?.resetBuffer();
        }
        try {
          oldInput?.close();
        } catch {}
        isConnecting = false;
        if (pingTimer) {
          clearInterval(pingTimer);
          pingTimer = null;
        }
        resetDragLock();
        if (loggedOut) return;
        setStatus('off', 'Terputus');
        if (!document.hidden) scheduleReconnect();
      };
    };

    const rtc = new RtcRemoteClient({
      secret: activeSecret,
      deviceLabel,
      deviceId,
      reqId,
      videoEl,
      audioEl: rtcAudioEl,
      canvas,
      isWan: isTailscaleHost(window.location.hostname),
      smoothMode,
      lipSyncMs,
      onAudioAutoplayBlocked: scheduleAudioAutoplayRecovery,
      onMediaPlay: () => {
        if (!audioEnabled && !loggedOut) void selectAudioTarget('phone', muteLaptop);
      },
      onMediaPause: () => {
        if (audioEnabled) void selectAudioTarget('laptop');
      },
      onConnected: (desktopW, desktopH) => {
        if (rtcClient !== rtc || loggedOut || myGen !== connectGen) {
          rtc.destroy();
          return;
        }
        isConnecting = false;
        reconnectDelayMs = 1000;
        reqId = '';
        wsFallbackWarned = false;
        health.markConnected(performance.now(), videoEl.currentTime || 0);
        activeCodecLabel = 'RTC';
        hasRenderedFrame = true;
        renderer.setRtcActive(true);
        glRenderer.setRtcVisible(true);
        setStatus('live', 'Live');
        screenBadge.style.display = 'none';
        if (desktopW > 0 && desktopH > 0) {
          renderer.setDesktopDims(desktopW, desktopH);
        }
        syncStreamState();
        syncRtcStatsActive();
        if (audioEnabled) {
          if (rtc.hasAudioTrack()) {
            closeAudioSocket();
            audioPlayer?.stop();
            void rtc.setAudioEnabled(true);
          } else {
            void ensureAudioPlayer().then((ap) => {
              ap.setWanMode(isTailscaleHost(window.location.hostname) || lastRttMs > 45);
              ap.resetBuffer();
            });
            openAudioSocket();
          }
        }
        if (pingTimer) clearInterval(pingTimer);
        pingTimer = window.setInterval(() => {
          const verdict = health.evaluateTick(
            performance.now(),
            videoEl.currentTime || 0,
            document.hidden,
            isVideoPaused()
          );
          if (verdict === 'reconnect') {
            showToast('Koneksi terputus total — menyambung ulang...');
            forceSeamlessReconnect();
            return;
          }
          if (verdict === 'request_keyframe') {
            sendControlBinary(encodeRequestKeyframe());
          }
          const ts = Math.floor(performance.now()) >>> 0;
          if (rtcClient === rtc && rtc.isControlOpen()) {
            rtc.sendControl(encodeRttPing(ts, lastRttMs));
          }
          if (audioWs && audioWs.readyState === WebSocket.OPEN) {
            audioWs.send(encodeRttPing(ts, lastRttMs));
          }
        }, 2500);
      },
      onControlPacket: (pkt) => {
        if (rtcClient !== rtc || loggedOut) return;
        health.markActivity(performance.now());
        if (pkt.type === 'cursor') {
          renderer.updateCursor(pkt.x, pkt.y);
        } else if (pkt.type === 'cursor_shape') {
          renderer.setCursorShape(pkt.width, pkt.height, pkt.hotX, pkt.hotY, pkt.rgba);
        } else if (pkt.type === 'telemetry') {
          hostBltMs = pkt.bltUs / 1000;
          hostEncMs = pkt.encodeUs / 1000;
          hostBweScale = pkt.bweScalePct;
          pcCpuPct = pkt.cpuPct;
          pcRamPct = pkt.ramPct;
          pcBattPct = pkt.battPct;
          pcCharging = pkt.charging;
          updateTelemetryText();
        } else if (pkt.type === 'desktop_dims') {
          renderer.setDesktopDims(pkt.width, pkt.height);
        } else if (pkt.type === 'pong') {
          const nowMs = performance.now();
          health.markPong(nowMs);
          lastRttMs = Math.max(1, ((Math.floor(nowMs) >>> 0) - pkt.tsMs) >>> 0);
          pad.setMinMoveInterval(lastRttMs > 45 ? 16 : 10);
          updateTelemetryText();
        }
      },
      onStats: (snap) => {
        if (rtcClient !== rtc || loggedOut) return;
        if (snap.bytesDelta > 0) health.markActivity(performance.now());
        currentFps = snap.fps;
        rxKbps = snap.kbps;
        rxBytesTotal += snap.bytesDelta;
        lastLossPct = snap.lossPct;
        lastJitterMs = snap.jitterMs;
        lastDecodeMs = snap.decodeMs;
        lastDroppedFrames = snap.framesDropped;
        if (snap.width > 0 && snap.height > 0) {
          streamW = snap.width;
          streamH = snap.height;
        }
        if (snap.rttMs > 0) lastRttMs = snap.rttMs;
        updateTelemetryText();
      },
      onFallbackToWs: () => {
        if (rtcClient === rtc) rtcClient = null;
        glRenderer.setRtcVisible(false);
        renderer.setRtcActive(false);
        openWebSocketFallback();
      },
      onDisconnected: () => {
        if (rtcClient !== rtc) return;
        rtcClient = null;
        glRenderer.setRtcVisible(false);
        renderer.setRtcActive(false);
        if (pingTimer) {
          clearInterval(pingTimer);
          pingTimer = null;
        }
        resetDragLock();
        isConnecting = false;
        if (loggedOut) return;
        setStatus('off', 'Terputus');
        if (!document.hidden) scheduleReconnect();
      },
    });
    rtcClient = rtc;
    void rtc.start();
  };

  void connect();
}

cleanupLegacyServiceWorkers();

if (window.location.pathname.startsWith('/host')) {
  document.documentElement.setAttribute('data-theme', 'dark');
  void import('./host').then((m) => m.bootHostConsole(app));
} else {
  const initialSecret = readInitialSecret();
  if (initialSecret) {
    bootRemote(initialSecret);
  } else {
    // Probe existing HttpOnly rl_auth cookie when localStorage is empty
    const probeUrl = `/api/check?device=${encodeURIComponent(detectDeviceLabel())}&device_id=${encodeURIComponent(getOrCreateDeviceId())}`;
    void fetch(probeUrl)
      .then(async (res) => {
        if (res.ok) {
          try {
            const data = (await res.json()) as { token?: string; device_id?: string };
            if (data.device_id && /^[a-zA-Z0-9_-]{8,64}$/.test(data.device_id)) {
              try {
                localStorage.setItem(DEVICE_ID_KEY, data.device_id);
              } catch {}
            }
            if (data.token) {
              saveSecret(data.token);
              bootRemote(data.token);
              return;
            }
          } catch {}
        }
        renderTokenGate();
      })
      .catch(() => renderTokenGate());
  }
}
