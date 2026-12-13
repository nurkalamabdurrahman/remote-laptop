import {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from 'react';
import { ClipboardCopy, ClipboardPaste, CornerDownLeft, Keyboard, X } from 'lucide-react';

export interface PhoneKeyboardHandle {
  openAndFocus: () => void;
  close: () => void;
}

interface PhoneKeyboardDockProps {
  open: boolean;
  onClose: () => void;
  permitted: boolean;
  clipboardText: string;
  send: (payload: Record<string, unknown>) => boolean;
}

type ModifierKey = 'ctrl' | 'alt' | 'shift' | 'win';

const SENTINEL = ' ';

const MODIFIERS: { key: ModifierKey; label: string }[] = [
  { key: 'ctrl', label: 'CTRL' },
  { key: 'alt', label: 'ALT' },
  { key: 'shift', label: 'SHIFT' },
  { key: 'win', label: 'WIN' },
];

const SPECIAL_KEYS: { label: string; keys: string[] }[] = [
  { label: 'ESC', keys: ['esc'] },
  { label: 'TAB', keys: ['tab'] },
  { label: 'ENTER', keys: ['enter'] },
  { label: 'BKSP', keys: ['backspace'] },
  { label: 'DEL', keys: ['del'] },
  { label: '←', keys: ['left'] },
  { label: '↑', keys: ['up'] },
  { label: '↓', keys: ['down'] },
  { label: '→', keys: ['right'] },
  { label: 'HOME', keys: ['home'] },
  { label: 'END', keys: ['end'] },
  { label: 'PGUP', keys: ['pgup'] },
  { label: 'PGDN', keys: ['pgdn'] },
  { label: 'CTRL+A', keys: ['ctrl', 'a'] },
  { label: 'CTRL+C', keys: ['ctrl', 'c'] },
  { label: 'CTRL+V', keys: ['ctrl', 'v'] },
  { label: 'CTRL+Z', keys: ['ctrl', 'z'] },
  { label: 'ALT+TAB', keys: ['alt', 'tab'] },
  { label: 'WIN+D', keys: ['win', 'd'] },
  { label: 'F1', keys: ['f1'] },
  { label: 'F2', keys: ['f2'] },
  { label: 'F3', keys: ['f3'] },
  { label: 'F4', keys: ['f4'] },
  { label: 'F5', keys: ['f5'] },
  { label: 'F6', keys: ['f6'] },
  { label: 'F7', keys: ['f7'] },
  { label: 'F8', keys: ['f8'] },
  { label: 'F9', keys: ['f9'] },
  { label: 'F10', keys: ['f10'] },
  { label: 'F11', keys: ['f11'] },
  { label: 'F12', keys: ['f12'] },
];

const KEYDOWN_MAP: Record<string, string> = {
  Escape: 'esc',
  Tab: 'tab',
  Delete: 'del',
  ArrowLeft: 'left',
  ArrowUp: 'up',
  ArrowDown: 'down',
  ArrowRight: 'right',
  Home: 'home',
  End: 'end',
  PageUp: 'pgup',
  PageDown: 'pgdn',
};

function commonPrefixLength(a: string, b: string): number {
  const max = Math.min(a.length, b.length);
  let i = 0;
  while (i < max && a[i] === b[i]) i++;
  return i;
}

export const PhoneKeyboardDock = forwardRef<PhoneKeyboardHandle, PhoneKeyboardDockProps>(
  function PhoneKeyboardDock({ open, onClose, permitted, clipboardText, send }, ref) {
    const [mode, setMode] = useState<'live' | 'draft'>('live');
    const [liveValue, setLiveValue] = useState(SENTINEL);
    const [draftValue, setDraftValue] = useState('');
    const [modifiers, setModifiers] = useState<ModifierKey[]>([]);
    const [lastSent, setLastSent] = useState('READY');
    const [bottomOffset, setBottomOffset] = useState(0);

    const liveInputRef = useRef<HTMLInputElement | null>(null);
    const draftInputRef = useRef<HTMLInputElement | null>(null);
    const prevValueRef = useRef<string>(SENTINEL);
    const composingRef = useRef(false);

    const resetLiveBuffer = useCallback(() => {
      prevValueRef.current = SENTINEL;
      setLiveValue(SENTINEL);
      requestAnimationFrame(() => {
        const el = liveInputRef.current;
        if (el && document.activeElement === el) {
          try {
            el.setSelectionRange(1, 1);
          } catch {}
        }
      });
    }, []);

    useImperativeHandle(
      ref,
      () => ({
        openAndFocus: () => {
          setMode('live');
          prevValueRef.current = SENTINEL;
          setLiveValue(SENTINEL);
          const el = liveInputRef.current;
          if (el) {
            el.focus();
            try {
              el.setSelectionRange(el.value.length, el.value.length);
            } catch {}
          }
        },
        close: () => {
          liveInputRef.current?.blur();
          draftInputRef.current?.blur();
          onClose();
        },
      }),
      [onClose]
    );

    useEffect(() => {
      if (clipboardText) {
        setDraftValue(clipboardText);
      }
    }, [clipboardText]);

    useEffect(() => {
      const vv = window.visualViewport;
      if (!vv) return;

      const updateOffset = () => {
        const offset = Math.max(0, window.innerHeight - vv.height - vv.offsetTop);
        setBottomOffset(Math.round(offset));
      };

      updateOffset();
      vv.addEventListener('resize', updateOffset);
      vv.addEventListener('scroll', updateOffset);
      return () => {
        vv.removeEventListener('resize', updateOffset);
        vv.removeEventListener('scroll', updateOffset);
      };
    }, []);

    const toggleModifier = (mod: ModifierKey) => {
      setModifiers((prev) =>
        prev.includes(mod) ? prev.filter((m) => m !== mod) : [...prev, mod]
      );
    };

    const sendCombo = useCallback(
      (keys: string[]) => {
        if (!permitted) return;
        const combined = Array.from(new Set([...modifiers, ...keys]));
        send({ type: 'key_combo', keys: combined });
        setLastSent(combined.join('+').toUpperCase());
        if (modifiers.length > 0) setModifiers([]);
      },
      [modifiers, permitted, send]
    );

    const processLiveDiff = useCallback(
      (nextVal: string) => {
        if (!permitted) {
          resetLiveBuffer();
          return;
        }

        const prev = prevValueRef.current;

        if (nextVal.length === 0) {
          const keys = [...modifiers, 'backspace'];
          send({ type: 'key_combo', keys });
          setLastSent(keys.join('+').toUpperCase());
          if (modifiers.length > 0) setModifiers([]);
          resetLiveBuffer();
          return;
        }

        const prefixLen = commonPrefixLength(prev, nextVal);
        const deletedCount = prev.length - prefixLen;
        const added = nextVal.slice(prefixLen);

        if (modifiers.length > 0 && added.length > 0) {
          for (const ch of added) {
            const keys = [...modifiers, ch.toLowerCase()];
            send({ type: 'key_combo', keys });
            setLastSent(keys.join('+').toUpperCase());
          }
          setModifiers([]);
          resetLiveBuffer();
          return;
        }

        if (deletedCount > 0) {
          for (let i = 0; i < deletedCount; i++) {
            send({ type: 'key_combo', keys: ['backspace'] });
          }
          setLastSent(deletedCount > 1 ? `BKSP ×${deletedCount}` : 'BKSP');
        }

        if (added.length > 0) {
          send({ type: 'key_text', text: added });
          setLastSent(added.length > 16 ? `${added.slice(0, 16)}…` : added);
        }

        if (nextVal.length > 24) {
          resetLiveBuffer();
        } else {
          prevValueRef.current = nextVal;
          setLiveValue(nextVal);
        }
      },
      [modifiers, permitted, resetLiveBuffer, send]
    );

    const handleLiveChange = (e: React.ChangeEvent<HTMLInputElement>) => {
      const val = e.target.value;
      setLiveValue(val);
      if (composingRef.current) return;
      processLiveDiff(val);
    };

    const handleLiveCompositionStart = () => {
      composingRef.current = true;
    };

    const handleLiveCompositionEnd = (e: React.CompositionEvent<HTMLInputElement>) => {
      composingRef.current = false;
      processLiveDiff(e.currentTarget.value);
    };

    const handleLiveKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
      if (!permitted) return;
      if (e.key === 'Enter') {
        e.preventDefault();
        sendCombo(['enter']);
        return;
      }
      const mapped = KEYDOWN_MAP[e.key];
      if (mapped) {
        e.preventDefault();
        sendCombo([mapped]);
      }
    };

    const sendDraft = (withEnter: boolean) => {
      if (!permitted) return;
      if (!draftValue && !withEnter) return;
      if (draftValue) {
        send({ type: 'key_text', text: withEnter ? draftValue + '\n' : draftValue });
        setLastSent(withEnter ? 'DRAFT+ENT' : 'DRAFT');
        setDraftValue('');
      } else if (withEnter) {
        sendCombo(['enter']);
      }
    };

    const showVisibleLive = open && mode === 'live' && permitted;

    return (
      <section
        className={open ? 'kb-dock' : ''}
        style={
          open
            ? { bottom: bottomOffset }
            : {
                position: 'fixed',
                left: -9999,
                top: 0,
                width: 1,
                height: 1,
                opacity: 0,
                pointerEvents: 'none',
              }
        }
        aria-label="Phone Keyboard Dock"
      >
        {open && (
          <>
            {/* Header & Mode Switch */}
            <div className="kb-dock-head">
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <Keyboard size={13} />
                <span className="mono" style={{ fontSize: 11, fontWeight: 800 }}>
                  PHONE KB
                </span>
                <button
                  className={`btn btn-sm ${mode === 'live' ? 'btn-active' : ''}`}
                  onClick={() => {
                    setMode('live');
                    resetLiveBuffer();
                    requestAnimationFrame(() => liveInputRef.current?.focus());
                  }}
                >
                  LIVE
                </button>
                <button
                  className={`btn btn-sm ${mode === 'draft' ? 'btn-active' : ''}`}
                  onClick={() => {
                    setMode('draft');
                    requestAnimationFrame(() => draftInputRef.current?.focus());
                  }}
                >
                  DRAFT
                </button>
              </div>

              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <span
                  className="mono"
                  style={{
                    fontSize: 10,
                    color: 'var(--muted)',
                    maxWidth: 110,
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                    whiteSpace: 'nowrap',
                  }}
                >
                  {lastSent}
                </span>
                <button
                  className="btn btn-sm btn-accent"
                  onClick={() => {
                    liveInputRef.current?.blur();
                    draftInputRef.current?.blur();
                    onClose();
                  }}
                  aria-label="Close keyboard"
                >
                  <X size={13} />
                </button>
              </div>
            </div>

            {!permitted ? (
              <div
                className="mono"
                style={{
                  padding: 10,
                  background: 'var(--accent)',
                  color: '#0A0A0A',
                  fontSize: 11,
                  fontWeight: 700,
                }}
              >
                MOUSE/KB PERMISSION BLOCKED BY HOST.
              </div>
            ) : (
              <>
                {/* Sticky Modifiers + Clipboard */}
                <div className="kb-key-strip">
                  {MODIFIERS.map((m) => {
                    const active = modifiers.includes(m.key);
                    return (
                      <button
                        key={m.key}
                        className={`btn btn-sm mono ${active ? 'btn-active' : ''}`}
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => toggleModifier(m.key)}
                      >
                        {m.label}
                      </button>
                    );
                  })}
                  <button
                    className="btn btn-sm mono"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => send({ type: 'clipboard_get' })}
                  >
                    <ClipboardCopy size={11} /> PULL
                  </button>
                  <button
                    className="btn btn-sm mono"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() =>
                      send({
                        type: 'clipboard_set',
                        text: mode === 'draft' ? draftValue : '',
                      })
                    }
                  >
                    <ClipboardPaste size={11} /> PUSH
                  </button>
                </div>

                {/* Special Keys Horizontal Strip */}
                <div className="kb-key-strip">
                  {SPECIAL_KEYS.map((item) => (
                    <button
                      key={item.label}
                      className="btn btn-sm mono"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => sendCombo(item.keys)}
                    >
                      {item.label}
                    </button>
                  ))}
                </div>
              </>
            )}
          </>
        )}

        {/* Single persistent live input node (never unmounted so synchronous focus holds across open) */}
        <div
          className={showVisibleLive ? 'kb-input-row' : ''}
          style={
            showVisibleLive
              ? undefined
              : {
                  position: 'fixed',
                  left: -9999,
                  top: 0,
                  width: 1,
                  height: 1,
                  opacity: 0,
                  pointerEvents: 'none',
                }
          }
        >
          <input
            ref={liveInputRef}
            className="input-raw kb-live-input"
            type="text"
            value={liveValue}
            onChange={handleLiveChange}
            onCompositionStart={handleLiveCompositionStart}
            onCompositionEnd={handleLiveCompositionEnd}
            onKeyDown={handleLiveKeyDown}
            autoComplete="off"
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
            enterKeyHint="send"
            aria-label="Live phone keyboard input"
            placeholder="Tap here & type with phone keyboard..."
          />
          {showVisibleLive && (
            <button
              className="btn btn-sm btn-invert"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => sendCombo(['enter'])}
              aria-label="Send Enter"
            >
              <CornerDownLeft size={13} /> ENT
            </button>
          )}
        </div>

        {open && permitted && mode === 'draft' && (
          <div className="kb-input-row">
            <input
              ref={draftInputRef}
              className="input-raw"
              type="text"
              value={draftValue}
              onChange={(e) => setDraftValue(e.target.value)}
              placeholder="Compose or paste text..."
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  sendDraft(true);
                }
              }}
            />
            <button
              className="btn btn-sm btn-invert"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => sendDraft(false)}
            >
              SEND
            </button>
            <button
              className="btn btn-sm"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => sendDraft(true)}
            >
              +ENT
            </button>
          </div>
        )}
      </section>
    );
  }
);
