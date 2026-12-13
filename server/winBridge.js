import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CS_PATH = path.join(__dirname, 'native', 'WinBridge.cs');
const EXE_PATH = path.join(__dirname, 'native', 'WinBridge.exe');
const CSC_PATH = 'C:\\Windows\\Microsoft.NET\\Framework64\\v4.0.30319\\csc.exe';

export function ensureWinBridgeCompiled() {
  const exeExists = fs.existsSync(EXE_PATH);
  let needsBuild = !exeExists;
  if (exeExists && fs.existsSync(CS_PATH)) {
    const csMtime = fs.statSync(CS_PATH).mtimeMs;
    const exeMtime = fs.statSync(EXE_PATH).mtimeMs;
    if (csMtime > exeMtime) needsBuild = true;
  }

  if (!needsBuild) return EXE_PATH;

  if (!fs.existsSync(CSC_PATH)) {
    throw new Error(`C# compiler not found at ${CSC_PATH}`);
  }

  execFileSync(
    CSC_PATH,
    [
      '/nologo',
      '/optimize+',
      '/r:System.Windows.Forms.dll',
      '/r:System.Drawing.dll',
      '/r:System.Web.Extensions.dll',
      `/out:${EXE_PATH}`,
      CS_PATH,
    ],
    { stdio: 'pipe' }
  );

  return EXE_PATH;
}

class WinBridgeClient {
  constructor(label = 'worker') {
    this.label = label;
    this.proc = null;
    this.rl = null;
    this.nextId = 1;
    this.pending = new Map();
    this.starting = null;
  }

  async ensureStarted() {
    if (this.proc && !this.proc.killed && this.proc.exitCode === null) {
      return;
    }
    if (this.starting) return this.starting;

    this.starting = (async () => {
      ensureWinBridgeCompiled();
      const proc = spawn(EXE_PATH, [], {
        stdio: ['pipe', 'pipe', 'pipe'],
        windowsHide: true,
      });

      this.proc = proc;
      this.rl = readline.createInterface({ input: proc.stdout });

      this.rl.on('line', (line) => {
        if (!line.trim()) return;
        try {
          const msg = JSON.parse(line);
          const entry = this.pending.get(String(msg.id));
          if (!entry) return;
          clearTimeout(entry.timer);
          this.pending.delete(String(msg.id));
          if (msg.ok) entry.resolve(msg.data);
          else entry.reject(new Error(msg.error || 'WinBridge command failed'));
        } catch {
          // Ignore malformed stdout line
        }
      });

      proc.stderr.on('data', (chunk) => {
        const text = chunk.toString().trim();
        if (text) console.error(`[WinBridge:${this.label} stderr]`, text);
      });

      proc.on('exit', (code) => {
        for (const [, entry] of this.pending) {
          clearTimeout(entry.timer);
          entry.reject(new Error(`WinBridge:${this.label} exited with code ${code}`));
        }
        this.pending.clear();
        this.proc = null;
        this.rl = null;
      });

      this.starting = null;
    })();

    return this.starting;
  }

  async call(cmd, params = {}, timeoutMs = 8000) {
    await this.ensureStarted();
    const id = String(this.nextId++);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`WinBridge:${this.label} timeout on ${cmd}`));
      }, timeoutMs);

      this.pending.set(id, { resolve, reject, timer });
      const line = JSON.stringify({ id, cmd, ...params }) + '\n';
      this.proc.stdin.write(line, 'utf8');
    });
  }

  ping() {
    return this.call('ping');
  }

  screenInfo() {
    return this.call('screen_info');
  }

  mouseMoveRel(dx, dy) {
    return this.call('mouse_move_rel', { dx: Math.round(dx), dy: Math.round(dy) });
  }

  mouseMoveAbs(nx, ny) {
    return this.call('mouse_move_abs', { nx, ny });
  }

  mouseClick(button = 'left', action = 'click') {
    return this.call('mouse_click', { button, action });
  }

  mouseScroll(dx, dy) {
    return this.call('mouse_scroll', { dx: Math.round(dx), dy: Math.round(dy) });
  }

  keyText(text) {
    return this.call('key_text', { text });
  }

  keyCombo(keys) {
    return this.call('key_combo', { keys });
  }

  clipboardGet() {
    return this.call('clipboard_get');
  }

  clipboardSet(text) {
    return this.call('clipboard_set', { text });
  }

  screenGrab(quality = 48, maxWidth = 800, force = false) {
    return this.call('screen_grab', { quality, maxWidth, force }, 10000);
  }

  dispose() {
    if (this.proc && !this.proc.killed) {
      this.proc.kill();
    }
  }
}

export const inputBridge = new WinBridgeClient('input');
export const screenBridge = new WinBridgeClient('screen');
export const winBridge = inputBridge;
