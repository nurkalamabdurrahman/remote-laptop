import { useCallback, useEffect, useRef, useState } from 'react';
import { Keyboard, LogOut } from 'lucide-react';
import { useStreamSocket } from '../hooks/useStreamSocket';
import { useWebSocketClient } from '../hooks/useWebSocketClient';
import { PermissionsMap, StreamQuality } from '../types';
import { PairGate } from './PairGate';
import { PhoneKeyboardDock, PhoneKeyboardHandle } from './PhoneKeyboardDock';
import { LayoutMode, UnifiedRemoteView } from './UnifiedRemoteView';

interface MobileRemoteProps {
  theme: 'light' | 'dark';
  onToggleTheme: () => void;
  onSwitchToHost?: () => void;
}

const TOKEN_STORAGE_KEY = 'remote_laptop_device_token_v1';

function detectDeviceLabel() {
  const ua = navigator.userAgent;
  if (/Android/i.test(ua)) return 'ANDROID CHROME';
  if (/iPhone|iPad/i.test(ua)) return 'IOS DEVICE';
  return 'MOBILE REMOTE';
}

function isLocalLanHost() {
  const h = window.location.hostname;
  return (
    h === 'localhost' ||
    h === '127.0.0.1' ||
    h.startsWith('192.168.') ||
    h.startsWith('10.') ||
    /^172\.(1[6-9]|2\d|3[01])\./.test(h)
  );
}

function readStoredToken(): string {
  try {
    return localStorage.getItem(TOKEN_STORAGE_KEY) || '';
  } catch {
    return '';
  }
}

function saveStoredToken(token: string) {
  try {
    if (token) localStorage.setItem(TOKEN_STORAGE_KEY, token);
    else localStorage.removeItem(TOKEN_STORAGE_KEY);
  } catch {}
}

export function MobileRemote({
  theme,
  onToggleTheme,
  onSwitchToHost,
}: MobileRemoteProps) {
  const params = new URLSearchParams(window.location.search);
  const initialPin = params.get('pin') || '';

  const [paired, setPaired] = useState(false);
  const [checkingAuth, setCheckingAuth] = useState(true);
  const [pairStatus, setPairStatus] = useState<'idle' | 'pending' | 'denied'>('idle');
  const [pairError, setPairError] = useState('');
  const [layoutMode, setLayoutMode] = useState<LayoutMode>('split');
  const [streamQuality, setStreamQuality] = useState<StreamQuality>(() =>
    isLocalLanHost() ? 'bal' : 'fast'
  );

  const [permissions, setPermissions] = useState<PermissionsMap>({
    screen: true,
    input: true,
  });
  const [hostStreaming, setHostStreaming] = useState(false);
  const [streamSource, setStreamSource] = useState<'auto' | 'webrtc' | 'native'>('auto');
  const [rtcStream, setRtcStream] = useState<MediaStream | null>(null);
  const [rtcVideoReady, setRtcVideoReady] = useState(false);
  const [clipboardText, setClipboardText] = useState('');
  const [toast, setToast] = useState('');
  const [kbOpen, setKbOpen] = useState(false);
  const [streamCreds, setStreamCreds] = useState<{
    clientId: string;
    streamKey: string;
  } | null>(null);

  const kbRef = useRef<PhoneKeyboardHandle | null>(null);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const pendingIceRef = useRef<RTCIceCandidateInit[]>([]);
  const rtcRequestedRef = useRef(false);
  const currentOfferIdRef = useRef<number | undefined>(undefined);
  const frameDrawerRef = useRef<((blob: Blob, onDrawn?: () => void) => void) | null>(null);
  const lastFrameBlobRef = useRef<Blob | null>(null);
  const sendRef = useRef<(p: Record<string, unknown>) => boolean>(() => false);
  const autoTriedOnSocketRef = useRef(false);
  const pinTriedRef = useRef(false);
  const lastCredsRef = useRef<{ pin: string; deviceName: string } | null>(
    initialPin ? { pin: initialPin, deviceName: detectDeviceLabel() } : null
  );

  const registerFrameDrawer = useCallback(
    (fn: ((blob: Blob, onDrawn?: () => void) => void) | null) => {
      frameDrawerRef.current = fn;
      if (fn && lastFrameBlobRef.current) {
        fn(lastFrameBlobRef.current);
      }
    },
    []
  );

  const showToast = useCallback((text: string) => {
    setToast(text);
    window.setTimeout(() => {
      setToast((cur) => (cur === text ? '' : cur));
    }, 2200);
  }, []);

  const closeRtc = useCallback(() => {
    if (pcRef.current) {
      try {
        pcRef.current.close();
      } catch {}
      pcRef.current = null;
    }
    pendingIceRef.current = [];
    rtcRequestedRef.current = false;
    currentOfferIdRef.current = undefined;
    setRtcVideoReady(false);
    setRtcStream(null);
  }, []);

  const handleStreamFrame = useCallback((blob: Blob, sendAck: () => void) => {
    lastFrameBlobRef.current = blob;
    if (frameDrawerRef.current) {
      frameDrawerRef.current(blob, sendAck);
    } else {
      sendAck();
    }
  }, []);

  const persistCookieAndToken = useCallback(async (token: string) => {
    saveStoredToken(token);
    try {
      await fetch('/api/auth/set-cookie', {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token }),
      });
    } catch {
      // localStorage fallback remains active
    }
  }, []);

  const handleWsMessage = useCallback(
    async (msg: any) => {
      switch (msg.type) {
        case 'auth_ok':
          setCheckingAuth(false);
          setPaired(true);
          setPairStatus('idle');
          setPairError('');
          if (msg.clientId && msg.streamKey) {
            setStreamCreds({ clientId: msg.clientId, streamKey: msg.streamKey });
          }
          if (msg.permissions) setPermissions(msg.permissions);
          setHostStreaming(Boolean(msg.hostStreaming));
          rtcRequestedRef.current = false;
          if (msg.deviceToken) {
            void persistCookieAndToken(msg.deviceToken);
          }
          break;

        case 'auth_auto_failed':
          setCheckingAuth(false);
          if (initialPin && !pinTriedRef.current) {
            pinTriedRef.current = true;
            sendRef.current({
              type: 'auth',
              pin: initialPin,
              deviceName: detectDeviceLabel(),
            });
          } else if (lastCredsRef.current && pairStatus === 'idle' && !pairError) {
            sendRef.current({
              type: 'auth',
              pin: lastCredsRef.current.pin,
              deviceName: lastCredsRef.current.deviceName,
            });
          }
          break;

        case 'auth_pending':
          setCheckingAuth(false);
          setPairStatus('pending');
          setPairError('');
          break;

        case 'auth_denied':
        case 'revoked':
          setCheckingAuth(false);
          setPaired(false);
          setStreamCreds(null);
          setPairStatus('denied');
          setPairError(msg.reason || 'Access denied');
          if (msg.type === 'revoked') {
            saveStoredToken('');
          }
          closeRtc();
          break;

        case 'permissions_update':
          if (msg.permissions) setPermissions(msg.permissions);
          if (typeof msg.hostStreaming === 'boolean') {
            setHostStreaming(msg.hostStreaming);
          }
          break;

        case 'host_stream_state': {
          const active = Boolean(msg.streaming);
          setHostStreaming(active);
          if (!active) {
            closeRtc();
          } else {
            rtcRequestedRef.current = false;
          }
          break;
        }

        case 'rtc_offer': {
          closeRtc();
          currentOfferIdRef.current = msg.offerId;
          const pc = new RTCPeerConnection({ iceServers: [] });
          pcRef.current = pc;

          pc.ontrack = (ev) => {
            if (ev.streams && ev.streams[0]) {
              setRtcStream(ev.streams[0]);
            } else {
              setRtcStream((prev) => {
                const ms = prev || new MediaStream();
                ms.addTrack(ev.track);
                return ms;
              });
            }
          };

          pc.onicecandidate = (ev) => {
            if (ev.candidate && pcRef.current === pc) {
              sendRef.current({
                type: 'rtc_ice',
                offerId: currentOfferIdRef.current,
                candidate: ev.candidate,
              });
            }
          };

          pc.onconnectionstatechange = () => {
            if (pc.connectionState === 'failed' || pc.connectionState === 'disconnected') {
              if (pcRef.current === pc) {
                closeRtc();
              }
            }
          };

          await pc.setRemoteDescription(new RTCSessionDescription(msg.sdp));
          for (const cand of pendingIceRef.current) {
            try {
              await pc.addIceCandidate(new RTCIceCandidate(cand));
            } catch {}
          }
          pendingIceRef.current = [];

          const answer = await pc.createAnswer();
          await pc.setLocalDescription(answer);
          sendRef.current({
            type: 'rtc_answer',
            offerId: currentOfferIdRef.current,
            sdp: pc.localDescription,
          });
          break;
        }

        case 'rtc_ice':
          if (pcRef.current && msg.candidate) {
            if (!pcRef.current.remoteDescription) {
              pendingIceRef.current.push(msg.candidate);
            } else {
              try {
                await pcRef.current.addIceCandidate(new RTCIceCandidate(msg.candidate));
              } catch {}
            }
          }
          break;

        case 'clipboard_value':
          setClipboardText(msg.text || '');
          showToast('Clipboard pulled from laptop');
          break;

        case 'toast':
          if (msg.message) showToast(msg.message);
          break;

        case 'error':
          if (msg.message) showToast(msg.message);
          break;
      }
    },
    [closeRtc, initialPin, pairError, pairStatus, persistCookieAndToken, showToast]
  );

  const { connected, rttMs, send } = useWebSocketClient(handleWsMessage);
  sendRef.current = send;

  const wantStreamSocket = Boolean(
    paired &&
      streamCreds &&
      layoutMode !== 'pad' &&
      permissions.screen &&
      (streamSource === 'native' || !rtcVideoReady)
  );

  useStreamSocket({
    enabled: wantStreamSocket,
    role: 'remote',
    clientId: streamCreds?.clientId,
    streamKey: streamCreds?.streamKey,
    rttMs,
    onFrame: handleStreamFrame,
  });

  const submitPair = useCallback(
    (pin: string, deviceName: string) => {
      lastCredsRef.current = { pin, deviceName };
      send({ type: 'auth', pin, deviceName });
    },
    [send]
  );

  // Reset auto-try flag on disconnect so WS reconnect resumes seamlessly with cookie/token
  useEffect(() => {
    if (!connected) {
      autoTriedOnSocketRef.current = false;
      return;
    }
    if (!paired && !autoTriedOnSocketRef.current) {
      autoTriedOnSocketRef.current = true;
      send({
        type: 'auth_auto',
        token: readStoredToken(),
        deviceName: detectDeviceLabel(),
      });
    }
  }, [connected, paired, send]);

  // Sync preferred stream quality preset whenever paired or toggled
  useEffect(() => {
    if (paired) {
      send({ type: 'stream_quality', quality: streamQuality });
    }
  }, [paired, send, streamQuality]);

  // Notify server when WebRTC video is actually playing so Host pauses binary relay
  useEffect(() => {
    if (!paired) return;
    send({ type: 'rtc_ready', ready: rtcVideoReady && streamSource !== 'native' });
  }, [paired, rtcVideoReady, send, streamSource]);

  // Keep instant binary stream active whenever Screen is visible & WebRTC isn't playing yet
  useEffect(() => {
    if (!paired) return;
    const screenVisible = layoutMode !== 'pad';
    const wantNative =
      screenVisible &&
      permissions.screen &&
      (streamSource === 'native' || !rtcVideoReady);

    if (wantNative) {
      send({ type: 'native_stream_start' });
    } else {
      send({ type: 'native_stream_stop' });
    }
  }, [layoutMode, paired, permissions.screen, rtcVideoReady, send, streamSource]);

  // Request WebRTC exactly once per Host stream session
  const requestWebRtcOnce = useCallback(() => {
    if (
      !paired ||
      layoutMode === 'pad' ||
      !permissions.screen ||
      !hostStreaming ||
      rtcStream ||
      streamSource === 'native' ||
      rtcRequestedRef.current
    ) {
      return;
    }
    rtcRequestedRef.current = true;
    send({ type: 'rtc_request_stream' });
  }, [hostStreaming, layoutMode, paired, permissions.screen, rtcStream, send, streamSource]);

  useEffect(() => {
    requestWebRtcOnce();
  }, [requestWebRtcOnce]);

  const handleManualRequestWebRtc = useCallback(() => {
    rtcRequestedRef.current = false;
    if (hostStreaming) {
      rtcRequestedRef.current = true;
      send({ type: 'rtc_request_stream' });
    }
  }, [hostStreaming, send]);

  const cycleQuality = useCallback(() => {
    setStreamQuality((q) => (q === 'fast' ? 'bal' : q === 'bal' ? 'hd' : 'fast'));
  }, []);

  const disconnectSession = async () => {
    kbRef.current?.close();
    setKbOpen(false);
    closeRtc();
    const token = readStoredToken();
    saveStoredToken('');
    lastCredsRef.current = null;
    send({ type: 'logout' });
    try {
      await fetch('/api/auth/logout', {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token }),
      });
    } catch {}
    setPaired(false);
    setStreamCreds(null);
    setPairStatus('idle');
    setPairError('');
  };

  const togglePhoneKeyboard = useCallback(() => {
    if (!permissions.input) {
      showToast('PAD + KB access disabled by Host');
      return;
    }
    if (kbOpen) {
      kbRef.current?.close();
      setKbOpen(false);
    } else {
      setKbOpen(true);
      kbRef.current?.openAndFocus();
    }
  }, [kbOpen, permissions.input, showToast]);

  if (!paired) {
    if (checkingAuth && connected) {
      return (
        <div
          style={{
            minHeight: '100dvh',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            padding: 20,
            background: 'var(--bg)',
          }}
        >
          <div className="mono" style={{ fontSize: 12, fontWeight: 700 }}>
            CHECKING TRUSTED DEVICE COOKIE...
          </div>
        </div>
      );
    }

    return (
      <PairGate
        initialPin={initialPin}
        initialDeviceName={detectDeviceLabel()}
        status={pairStatus}
        errorMsg={pairError}
        connected={connected}
        onPair={submitPair}
      />
    );
  }

  const showingRtc = Boolean(rtcStream) && rtcVideoReady && streamSource !== 'native';

  return (
    <div className="mobile-shell">
      {/* Compact Telemetry & Mode Topbar */}
      <header className="mobile-topbar">
        <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
          <span className={`pill-tag ${connected ? 'live' : 'warn'}`}>
            {connected ? '●' : 'OFF'}
          </span>
          <span className="mono" style={{ fontSize: 10, fontWeight: 700 }}>
            {rttMs !== null ? `${rttMs}MS` : '--'}
          </span>
          <span className="pill-tag">{showingRtc ? 'RTC' : 'SNAP'}</span>
        </div>

        {/* Unified Layout Switcher */}
        <div className="layout-switch">
          {(['split', 'screen', 'pad'] as LayoutMode[]).map((m) => (
            <button
              key={m}
              className={`btn btn-xs ${layoutMode === m ? 'btn-invert' : ''}`}
              onClick={() => setLayoutMode(m)}
            >
              {m === 'split' ? 'SPLIT' : m === 'screen' ? 'SCR' : 'PAD'}
            </button>
          ))}
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
          <button
            className={`btn btn-xs ${kbOpen ? 'btn-active' : ''}`}
            disabled={!permissions.input}
            onClick={togglePhoneKeyboard}
            aria-label="Toggle keyboard"
          >
            <Keyboard size={12} />
          </button>
          <button className="btn btn-xs" onClick={onToggleTheme}>
            {theme === 'light' ? 'DRK' : 'PPR'}
          </button>
          {onSwitchToHost && (
            <button className="btn btn-xs" onClick={onSwitchToHost}>
              HST
            </button>
          )}
          <button
            className="btn btn-xs btn-accent"
            onClick={disconnectSession}
            title="Logout & revoke device cookie"
            aria-label="Logout"
          >
            <LogOut size={12} />
          </button>
        </div>
      </header>

      {/* Toast Notification Strip */}
      {toast && (
        <div
          className="mono"
          style={{
            padding: '5px 8px',
            background: 'var(--active)',
            color: '#0A0A0A',
            borderBottom: 'var(--border)',
            fontSize: 10,
            fontWeight: 700,
            flexShrink: 0,
          }}
        >
          {toast}
        </div>
      )}

      {/* Unified Screen + Pad Workspace */}
      <main className="mobile-content">
        <UnifiedRemoteView
          layoutMode={layoutMode}
          screenPermitted={permissions.screen}
          inputPermitted={permissions.input}
          hostStreaming={hostStreaming}
          rtcStream={rtcStream}
          rtcVideoReady={rtcVideoReady}
          onRtcPlaying={() => setRtcVideoReady(true)}
          streamSource={streamSource}
          onChangeSource={setStreamSource}
          onRequestWebRtc={handleManualRequestWebRtc}
          streamQuality={streamQuality}
          onCycleQuality={cycleQuality}
          rttMs={rttMs}
          registerFrameDrawer={registerFrameDrawer}
          kbOpen={kbOpen}
          onOpenKeyboard={togglePhoneKeyboard}
          send={send}
        />
      </main>

      <PhoneKeyboardDock
        ref={kbRef}
        open={kbOpen}
        onClose={() => setKbOpen(false)}
        permitted={permissions.input}
        clipboardText={clipboardText}
        send={send}
      />
    </div>
  );
}
