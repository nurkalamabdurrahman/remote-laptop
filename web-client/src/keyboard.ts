import { computeTextDiff } from './inputMath';
import { ACTION, encodeTextUtf8, encodeVkKey } from './protocol';

const SENTINEL = '\u200B';

export const VK = {
  BACK: 0x08,
  TAB: 0x09,
  RETURN: 0x0d,
  SHIFT: 0x10,
  CONTROL: 0x11,
  MENU: 0x12, // Alt
  ESCAPE: 0x1b,
  LEFT: 0x25,
  UP: 0x26,
  RIGHT: 0x27,
  DOWN: 0x28,
  DELETE: 0x2e,
  LWIN: 0x5b,
} as const;

const KEYDOWN_VK: Record<string, number> = {
  Escape: VK.ESCAPE,
  Tab: VK.TAB,
  Delete: VK.DELETE,
  ArrowLeft: VK.LEFT,
  ArrowUp: VK.UP,
  ArrowDown: VK.DOWN,
  ArrowRight: VK.RIGHT,
};

const STICKY_CHAR_VK: Record<string, number> = {
  ' ': 0x20,
  '-': 0xbd,
  '=': 0xbb,
  '[': 0xdb,
  ']': 0xdd,
  '\\': 0xdc,
  ';': 0xba,
  "'": 0xde,
  ',': 0xbc,
  '.': 0xbe,
  '/': 0xbf,
};

export class KeyboardController {
  private dock: HTMLElement;
  private input: HTMLInputElement;
  private modButtons = new Map<number, HTMLButtonElement>();
  private stickyMods = new Set<number>();
  private sendBinary: (buf: ArrayBuffer) => void;
  private prevValue = SENTINEL;
  private composing = false;
  private skipNextCompositionEnd = false;
  private open = false;
  private onToggleState?: (open: boolean) => void;
  private viewportSync: (() => void) | null = null;
  private blurRelease: (() => void) | null = null;
  private visRelease: (() => void) | null = null;
  private syncTimers: number[] = [];

  constructor(opts: {
    dock: HTMLElement;
    sendBinary: (buf: ArrayBuffer) => void;
    onToggleState?: (open: boolean) => void;
  }) {
    this.dock = opts.dock;
    this.sendBinary = opts.sendBinary;
    this.onToggleState = opts.onToggleState;

    this.dock.innerHTML = `
      <div class="kb-row" id="kb-mods-row">
        <button class="btn btn-xs mono" data-mod="${VK.CONTROL}">CTRL</button>
        <button class="btn btn-xs mono" data-mod="${VK.MENU}">ALT</button>
        <button class="btn btn-xs mono" data-mod="${VK.LWIN}">WIN</button>
        <button class="btn btn-xs mono" data-vk="${VK.ESCAPE}">ESC</button>
        <button class="btn btn-xs mono" data-vk="${VK.TAB}">TAB</button>
        <button class="btn btn-xs mono" data-vk="${VK.DELETE}">DEL</button>
        <button class="btn btn-xs mono" data-vk="${VK.LEFT}">←</button>
        <button class="btn btn-xs mono" data-vk="${VK.UP}">↑</button>
        <button class="btn btn-xs mono" data-vk="${VK.DOWN}">↓</button>
        <button class="btn btn-xs mono" data-vk="${VK.RIGHT}">→</button>
        <button class="btn btn-xs mono" id="kb-win-d">WIN+D</button>
      </div>
      <div class="kb-input-wrap">
        <input id="kb-live-input" class="kb-input" type="text" autocomplete="off" autocorrect="off" autocapitalize="none" spellcheck="false" enterkeyhint="send" placeholder="Ketik ke laptop..." />
        <button class="btn btn-xs mono" id="kb-clear">CLR</button>
        <button class="btn btn-xs btn-invert" id="kb-enter">↵</button>
        <button class="btn btn-xs btn-accent mono" id="kb-close">✕</button>
      </div>
    `;

    this.input = this.dock.querySelector('#kb-live-input') as HTMLInputElement;
    this.input.value = SENTINEL;

    const keepFocus = (e: Event) => e.preventDefault();
    this.dock.querySelectorAll<HTMLButtonElement>('button').forEach((btn) => {
      if (btn.id === 'kb-close') return;
      btn.addEventListener('mousedown', keepFocus);
      btn.addEventListener('pointerdown', keepFocus);
    });

    this.dock.querySelectorAll<HTMLButtonElement>('[data-mod]').forEach((btn) => {
      const vk = Number(btn.dataset.mod);
      this.modButtons.set(vk, btn);
      btn.addEventListener('click', () => this.toggleModifier(vk));
    });

    this.dock.querySelectorAll<HTMLButtonElement>('[data-vk]').forEach((btn) => {
      const vk = Number(btn.dataset.vk);
      btn.addEventListener('click', () => this.sendVkWithModifiers(vk));
    });

    this.dock.querySelector('#kb-win-d')?.addEventListener('click', () => {
      if (this.stickyMods.size > 0) this.releaseAllSticky();
      this.sendBinary(encodeVkKey(VK.LWIN, ACTION.DOWN));
      this.sendBinary(encodeVkKey(0x44, ACTION.DOWN));
      this.sendBinary(encodeVkKey(0x44, ACTION.UP));
      this.sendBinary(encodeVkKey(VK.LWIN, ACTION.UP));
    });

    this.dock.querySelector('#kb-clear')?.addEventListener('click', () => {
      this.resetBuffer();
      this.input.focus();
    });

    this.dock.querySelector('#kb-enter')?.addEventListener('click', () => {
      if (this.composing) {
        this.composing = false;
        this.skipNextCompositionEnd = true;
      }
      this.sendVkWithModifiers(VK.RETURN);
      this.resetBuffer();
    });

    this.dock.querySelector('#kb-close')?.addEventListener('click', () => this.close());

    this.bindInputEvents();
    this.bindViewportAnchor();
  }

  public isOpen(): boolean {
    return this.open;
  }

  public toggleOpenAndFocus(): void {
    if (this.open) {
      this.close();
      return;
    }
    this.open = true;
    this.dock.classList.add('open');
    this.onToggleState?.(true);
    this.resetBuffer();
    this.input.focus();
    this.scheduleViewportSync();
  }

  public close(): void {
    this.open = false;
    this.composing = false;
    this.skipNextCompositionEnd = false;
    this.clearSyncTimers();
    this.dock.classList.remove('open');
    this.dock.style.bottom = '0px';
    document.documentElement.style.removeProperty('--vv-height');
    this.input.blur();
    this.releaseAllSticky();
    this.onToggleState?.(false);
  }

  private toggleModifier(vk: number): void {
    const btn = this.modButtons.get(vk);
    if (this.stickyMods.has(vk)) {
      this.stickyMods.delete(vk);
      this.sendBinary(encodeVkKey(vk, ACTION.UP));
      btn?.classList.remove('btn-active');
    } else {
      this.stickyMods.add(vk);
      this.sendBinary(encodeVkKey(vk, ACTION.DOWN));
      btn?.classList.add('btn-active');
    }
  }

  private releaseAllSticky(): void {
    for (const vk of this.stickyMods) {
      this.sendBinary(encodeVkKey(vk, ACTION.UP));
      this.modButtons.get(vk)?.classList.remove('btn-active');
    }
    this.stickyMods.clear();
  }

  private sendVkWithModifiers(vk: number): void {
    this.sendBinary(encodeVkKey(vk, ACTION.DOWN));
    this.sendBinary(encodeVkKey(vk, ACTION.UP));
    if (this.stickyMods.size > 0) this.releaseAllSticky();
  }

  private resetBuffer(): void {
    this.prevValue = SENTINEL;
    this.input.value = SENTINEL;
    requestAnimationFrame(() => {
      if (document.activeElement === this.input) {
        try {
          this.input.setSelectionRange(1, 1);
        } catch {}
      }
    });
  }

  private processDiff(nextVal: string): void {
    const { deleted, added, sendBackOnEmpty } = computeTextDiff(this.prevValue, nextVal, SENTINEL);
    if (sendBackOnEmpty) {
      this.sendVkWithModifiers(VK.BACK);
      this.resetBuffer();
      return;
    }

    if (this.stickyMods.size > 0 && added.length > 0) {
      for (const ch of added) {
        const code = ch.toUpperCase().charCodeAt(0);
        const mapped = STICKY_CHAR_VK[ch];
        const vk = (code >= 0x41 && code <= 0x5a) || (code >= 0x30 && code <= 0x39) ? code : mapped;
        if (vk) {
          this.sendBinary(encodeVkKey(vk, ACTION.DOWN));
          this.sendBinary(encodeVkKey(vk, ACTION.UP));
        }
      }
      this.releaseAllSticky();
      this.resetBuffer();
      return;
    }

    for (let i = 0; i < deleted; i++) {
      this.sendVkWithModifiers(VK.BACK);
    }

    if (added.length > 0) {
      this.sendBinary(encodeTextUtf8(added));
    }

    if (nextVal.length === 0) {
      this.resetBuffer();
    } else {
      this.prevValue = nextVal;
    }
  }

  private bindInputEvents(): void {
    const keepSentinelCaret = () => {
      if (this.input.value.startsWith(SENTINEL) && (this.input.selectionStart ?? 0) === 0) {
        try {
          const end = Math.max(1, this.input.selectionEnd ?? 1);
          this.input.setSelectionRange(1, end);
        } catch {}
      }
    };

    this.input.addEventListener('focus', () => {
      keepSentinelCaret();
      this.scheduleViewportSync();
    });
    this.input.addEventListener('click', keepSentinelCaret);
    this.input.addEventListener('compositionstart', () => {
      this.composing = true;
    });
    this.input.addEventListener('compositionend', () => {
      this.composing = false;
      if (this.skipNextCompositionEnd) {
        this.skipNextCompositionEnd = false;
        this.resetBuffer();
        return;
      }
      this.processDiff(this.input.value);
    });
    this.input.addEventListener('input', () => {
      if (this.composing) return;
      this.processDiff(this.input.value);
    });
    this.input.addEventListener('keydown', (e) => {
      const cleanVal = this.input.value.startsWith(SENTINEL)
        ? this.input.value.slice(SENTINEL.length)
        : this.input.value;
      if (
        e.key === 'Backspace' &&
        cleanVal.length === 0 &&
        (this.input.selectionStart ?? 0) <= 1
      ) {
        e.preventDefault();
        if (this.composing) {
          this.composing = false;
          this.skipNextCompositionEnd = true;
        }
        this.sendVkWithModifiers(VK.BACK);
        this.resetBuffer();
        return;
      }
      if (e.key === 'Enter') {
        e.preventDefault();
        if (this.composing) {
          this.composing = false;
          this.skipNextCompositionEnd = true;
        }
        this.sendVkWithModifiers(VK.RETURN);
        this.resetBuffer();
        return;
      }
      const mapped = KEYDOWN_VK[e.key];
      if (mapped) {
        e.preventDefault();
        this.sendVkWithModifiers(mapped);
      }
    });
  }

  private clearSyncTimers(): void {
    for (const id of this.syncTimers) clearTimeout(id);
    this.syncTimers = [];
  }

  private scheduleViewportSync(): void {
    this.clearSyncTimers();
    this.viewportSync?.();
    this.syncTimers.push(
      window.setTimeout(() => this.viewportSync?.(), 120),
      window.setTimeout(() => this.viewportSync?.(), 320)
    );
  }

  private bindViewportAnchor(): void {
    const vv = window.visualViewport;
    const sync = () => {
      if (!this.open) {
        this.dock.style.bottom = '0px';
        document.documentElement.style.removeProperty('--vv-height');
        return;
      }
      if (vv) {
        const offset = Math.max(0, Math.round(window.innerHeight - vv.height - vv.offsetTop));
        this.dock.style.bottom = `${offset}px`;
        document.documentElement.style.setProperty('--vv-height', `${Math.round(vv.height)}px`);
      }
    };
    this.viewportSync = sync;
    vv?.addEventListener('resize', sync);
    vv?.addEventListener('scroll', sync);
    window.addEventListener('resize', sync);
    document.addEventListener('fullscreenchange', sync);

    const onBlur = () => {
      if (this.stickyMods.size > 0) this.releaseAllSticky();
    };
    const onVisChange = () => {
      if (document.hidden && this.stickyMods.size > 0) this.releaseAllSticky();
    };
    this.blurRelease = onBlur;
    this.visRelease = onVisChange;
    window.addEventListener('blur', onBlur);
    document.addEventListener('visibilitychange', onVisChange);
  }

  public destroy(): void {
    this.clearSyncTimers();
    const vv = window.visualViewport;
    if (this.viewportSync) {
      vv?.removeEventListener('resize', this.viewportSync);
      vv?.removeEventListener('scroll', this.viewportSync);
      window.removeEventListener('resize', this.viewportSync);
      document.removeEventListener('fullscreenchange', this.viewportSync);
      this.viewportSync = null;
    }
    if (this.blurRelease) {
      window.removeEventListener('blur', this.blurRelease);
      this.blurRelease = null;
    }
    if (this.visRelease) {
      document.removeEventListener('visibilitychange', this.visRelease);
      this.visRelease = null;
    }
    document.documentElement.style.removeProperty('--vv-height');
    this.releaseAllSticky();
  }
}
