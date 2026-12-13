import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const LOCAL_BINARY = path.join(__dirname, 'native', 'cloudflared.exe');
const QUICK_URL_REGEX = /https:\/\/[a-z0-9-]+\.trycloudflare\.com/i;
const DOWNLOAD_URL =
  'https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe';

export function findCloudflaredBinary() {
  const candidates = [
    LOCAL_BINARY,
    'C:\\Program Files (x86)\\cloudflared\\cloudflared.exe',
    'C:\\Program Files\\cloudflared\\cloudflared.exe',
    process.env.LOCALAPPDATA
      ? path.join(process.env.LOCALAPPDATA, 'Microsoft\\WinGet\\Links\\cloudflared.exe')
      : '',
  ].filter(Boolean);

  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }

  try {
    const out = execFileSync('where.exe', ['cloudflared'], {
      stdio: ['ignore', 'pipe', 'ignore'],
    })
      .toString()
      .split(/\r?\n/)
      .map((l) => l.trim())
      .find(Boolean);
    if (out && fs.existsSync(out)) return out;
  } catch {
    // Not on PATH
  }

  return null;
}

const tunnelState = {
  status: 'off', // 'off' | 'starting' | 'online' | 'error'
  publicUrl: null,
  error: null,
  installed: Boolean(findCloudflaredBinary()),
  binaryPath: findCloudflaredBinary(),
};

let tunnelProc = null;
let stopRequested = false;
let downloadPromise = null;

async function ensureCloudflaredBinary() {
  const existing = findCloudflaredBinary();
  if (existing) return existing;
  if (downloadPromise) return downloadPromise;

  downloadPromise = (async () => {
    const dir = path.dirname(LOCAL_BINARY);
    if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
    const res = await fetch(DOWNLOAD_URL);
    if (!res.ok) {
      throw new Error(`Download failed (HTTP ${res.status})`);
    }
    const buf = Buffer.from(await res.arrayBuffer());
    const tmpPath = LOCAL_BINARY + '.tmp';
    fs.writeFileSync(tmpPath, buf);
    fs.renameSync(tmpPath, LOCAL_BINARY);
    return LOCAL_BINARY;
  })().finally(() => {
    downloadPromise = null;
  });

  return downloadPromise;
}

export function getTunnelState() {
  const bin = findCloudflaredBinary();
  tunnelState.installed = Boolean(bin);
  tunnelState.binaryPath = bin;
  return {
    status: tunnelState.status,
    publicUrl: tunnelState.publicUrl,
    error: tunnelState.error,
    installed: tunnelState.installed,
  };
}

export function stopTunnel(onChange) {
  stopRequested = true;
  if (tunnelProc) {
    try {
      tunnelProc.kill();
    } catch {}
    tunnelProc = null;
  }
  tunnelState.status = 'off';
  tunnelState.publicUrl = null;
  tunnelState.error = null;
  onChange?.(getTunnelState());
}

export async function startTunnel(port, onChange) {
  if (tunnelProc && (tunnelState.status === 'starting' || tunnelState.status === 'online')) {
    onChange?.(getTunnelState());
    return;
  }

  stopRequested = false;
  tunnelState.status = 'starting';
  tunnelState.publicUrl = null;
  tunnelState.error = null;
  onChange?.(getTunnelState());

  let bin = findCloudflaredBinary();
  if (!bin) {
    try {
      bin = await ensureCloudflaredBinary();
    } catch (err) {
      tunnelState.status = 'error';
      tunnelState.publicUrl = null;
      tunnelState.error =
        'Auto-download cloudflared failed: ' + (err?.message || 'Unknown error');
      onChange?.(getTunnelState());
      return;
    }
  }

  if (stopRequested) {
    tunnelState.status = 'off';
    onChange?.(getTunnelState());
    return;
  }

  tunnelState.installed = true;
  tunnelState.binaryPath = bin;

  const token = (process.env.CLOUDFLARE_TUNNEL_TOKEN || '').trim();
  const args = token
    ? ['tunnel', '--no-autoupdate', 'run', '--token', token]
    : ['tunnel', '--no-autoupdate', '--url', `http://127.0.0.1:${port}`];

  const proc = spawn(bin, args, {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  });
  tunnelProc = proc;

  const handleOutput = (chunk) => {
    const text = chunk.toString();
    const match = text.match(QUICK_URL_REGEX);
    if (match && tunnelState.publicUrl !== match[0]) {
      tunnelState.status = 'online';
      tunnelState.publicUrl = match[0];
      tunnelState.error = null;
      onChange?.(getTunnelState());
    }
  };

  proc.stdout.on('data', handleOutput);
  proc.stderr.on('data', handleOutput);

  proc.on('error', (err) => {
    if (tunnelProc === proc) tunnelProc = null;
    tunnelState.status = 'error';
    tunnelState.publicUrl = null;
    tunnelState.error = err.message || 'Failed to launch cloudflared';
    onChange?.(getTunnelState());
  });

  proc.on('exit', (code) => {
    if (tunnelProc === proc) tunnelProc = null;
    if (stopRequested) {
      tunnelState.status = 'off';
      tunnelState.publicUrl = null;
      tunnelState.error = null;
    } else if (tunnelState.status !== 'error') {
      tunnelState.status = 'error';
      tunnelState.publicUrl = null;
      tunnelState.error = `cloudflared exited unexpectedly (code ${code ?? 'unknown'})`;
    }
    onChange?.(getTunnelState());
  });
}

function cleanupTunnel() {
  if (tunnelProc) {
    try {
      tunnelProc.kill();
    } catch {}
    tunnelProc = null;
  }
}

process.on('exit', cleanupTunnel);
process.on('SIGINT', () => {
  cleanupTunnel();
  process.exit(0);
});
process.on('SIGTERM', () => {
  cleanupTunnel();
  process.exit(0);
});
