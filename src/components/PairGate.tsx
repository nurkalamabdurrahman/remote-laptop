import { useState } from 'react';
import { Delete, ShieldCheck } from 'lucide-react';

interface PairGateProps {
  initialPin: string;
  initialDeviceName: string;
  status: 'idle' | 'pending' | 'denied';
  errorMsg: string;
  connected: boolean;
  onPair: (pin: string, deviceName: string) => void;
}

export function PairGate({
  initialPin,
  initialDeviceName,
  status,
  errorMsg,
  connected,
  onPair,
}: PairGateProps) {
  const [pin, setPin] = useState(initialPin.slice(0, 6));
  const [deviceName, setDeviceName] = useState(initialDeviceName);

  const pressDigit = (d: string) => {
    setPin((prev) => (prev.length < 6 ? prev + d : prev));
  };

  const backspace = () => {
    setPin((prev) => prev.slice(0, -1));
  };

  const submit = () => {
    if (pin.length === 6) {
      onPair(pin, deviceName.trim() || 'PHONE');
    }
  };

  return (
    <div
      style={{
        minHeight: '100dvh',
        display: 'flex',
        flexDirection: 'column',
        justifyContent: 'space-between',
        background: 'var(--bg)',
      }}
    >
      <div style={{ padding: 16, borderBottom: 'var(--border)' }}>
        <div className="label-xs" style={{ marginBottom: 4 }}>
          REMOTE.LAPTOP // ACCESS GATE
        </div>
        <div style={{ fontSize: 24, fontWeight: 700, letterSpacing: '-0.04em' }}>
          ENTER 6-DIGIT HOST PIN
        </div>
      </div>

      <div style={{ padding: 16, display: 'flex', flexDirection: 'column', gap: 12 }}>
        <div>
          <div className="label-xs" style={{ marginBottom: 4 }}>
            DEVICE LABEL
          </div>
          <input
            className="input-raw"
            value={deviceName}
            maxLength={24}
            onChange={(e) => setDeviceName(e.target.value)}
            placeholder="MY PHONE"
          />
        </div>

        <div className="pin-display">{pin.padEnd(6, '_')}</div>

        {status === 'pending' && (
          <div
            className="mono"
            style={{
              padding: 10,
              border: 'var(--border)',
              background: 'var(--active)',
              color: '#0A0A0A',
              fontSize: 12,
              fontWeight: 700,
            }}
          >
            PIN ACCEPTED. WAITING FOR HOST APPROVAL ON LAPTOP...
          </div>
        )}

        {errorMsg && (
          <div
            className="mono"
            style={{
              padding: 10,
              border: 'var(--border)',
              background: 'var(--accent)',
              color: '#0A0A0A',
              fontSize: 12,
              fontWeight: 700,
            }}
          >
            {errorMsg}
          </div>
        )}
      </div>

      <div>
        <div className="keypad-grid">
          {['1', '2', '3', '4', '5', '6', '7', '8', '9'].map((d) => (
            <button key={d} className="keypad-btn" onClick={() => pressDigit(d)}>
              {d}
            </button>
          ))}
          <button className="keypad-btn" onClick={() => setPin('')}>
            CLR
          </button>
          <button className="keypad-btn" onClick={() => pressDigit('0')}>
            0
          </button>
          <button className="keypad-btn" onClick={backspace} aria-label="Backspace">
            <Delete size={20} style={{ margin: '0 auto' }} />
          </button>
        </div>

        <button
          className="btn btn-invert"
          style={{ width: '100%', padding: 16, fontSize: 14, borderLeft: 'none', borderRight: 'none', borderBottom: 'none' }}
          disabled={!connected || pin.length !== 6 || status === 'pending'}
          onClick={submit}
        >
          <ShieldCheck size={16} />
          {connected ? 'CONNECT TO LAPTOP' : 'CONNECTING SERVER...'}
        </button>
      </div>
    </div>
  );
}
