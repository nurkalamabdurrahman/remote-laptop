import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Activity,
  Copy,
  Globe,
  Monitor,
  RefreshCw,
  ShieldAlert,
  Smartphone,
  StopCircle,
  Wifi,
} from 'lucide-react';
import { useStreamSocket } from '../hooks/useStreamSocket';
import { useWebSocketClient } from '../hooks/useWebSocketClient';
import {
  HostState,
  PermissionKey,
  PermissionsMap,
  ServerInfoResponse,
  StreamQuality,
  TunnelState,
} from '../types';

interface HostConsoleProps {
  theme: 'light' | 'dark';
  onToggleTheme: () => void;
  onSwitchPreviewRemote?: () => void;
}

const PERMISSION_LABELS: { key: PermissionKey; title: string; desc: string }[] = [
  { key: 'screen', title: 'SCREEN', desc: 'Live WebRTC & Snap stream' },
  { key: 'input', title: 'PAD + KEYBOARD', desc: 'Mouse, touch & phone keyboard' },
];

export function HostConsole({
  theme,
  onToggleTheme,
  onSwitchPreviewRemote,
}: HostConsoleProps) {
  const [serverInfo, setServerInfo] = useState<ServerInfoResponse | null>(null);
  const [selectedIp, setSelectedIp] = useState<string>('');
  const [hostState, setHostState] = useState<HostState | null>(null);
  const [streamProfile, setStreamProfile] = useState<'motion' | 'crisp'>('motion');
  const [streaming, setStreaming] = useState(false);
  const [relayActive, setRelayActive] = useState(false);
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [linkTab, setLinkTab] = useState<'lan' | 'internet'>('lan');
  const [tunnelState, setTunnelState] = useState<TunnelState | null>(null);

  const streamRef = useRef<MediaStream | null>(null);
  const peersRef = useRef<Map<string, RTCPeerConnection>>(new Map());
  const pendingIceRef = useRef<Map<string, RTCIceCandidateInit[]>>(new Map());
  const lastOfferTsRef = useRef<Map<string, number>>(new Map());
  const offerSeqRef = useRef(0);
  const clientOfferIdRef = useRef<Map<string, number>>(new Map());
  const previewVideoRef = useRef<HTMLVideoElement | null>(null);
  const relayCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const relayQualityRef = useRef<StreamQuality>('bal');
  const sendRef = useRef<(p: Record<string, unknown>) => boolean>(() => false);
  const sendBinaryRef = useRef<(d: Blob | ArrayBuffer) => boolean>(() => false);
  const getBufferedAmountRef = useRef<() => number>(() => 0);

  const loadInfo = useCallback(async (ipOverride?: string) => {
    const query = ipOverride ? `?ip=${encodeURIComponent(ipOverride)}` : '';
    const res = await fetch(`/api/info${query}`);
    const data: ServerInfoResponse = await res.json();
    setServerInfo(data);
    setSelectedIp(data.primaryIp);
    if (data.tunnel) {
      setTunnelState(data.tunnel);
      if (data.tunnel.status === 'online') {
        setLinkTab('internet');
      }
    }
  }, []);

  const closeAllPeers = useCallback(() => {
    for (const pc of peersRef.current.values()) {
      try {
        pc.close();
      } catch {}
    }
    peersRef.current.clear();
    pendingIceRef.current.clear();
    lastOfferTsRef.current.clear();
    clientOfferIdRef.current.clear();
  }, []);

  const stopScreenShare = useCallback(() => {
    closeAllPeers();
    if (streamRef.current) {
      for (const track of streamRef.current.getTracks()) {
        try {
          track.stop();
        } catch {}
      }
      streamRef.current = null;
    }
    if (previewVideoRef.current) {
      previewVideoRef.current.srcObject = null;
    }
    setStreaming(false);
    setRelayActive(false);
    sendRef.current({ type: 'host_stream_state', streaming: false });
  }, [closeAllPeers]);

  const startOfferForClient = useCallback(
    async (clientId: string) => {
      const stream = streamRef.current;
      if (!stream) return;

      const existing = peersRef.current.get(clientId);
      const lastTs = lastOfferTsRef.current.get(clientId) || 0;
      if (
        existing &&
        (existing.connectionState === 'new' ||
          existing.connectionState === 'connecting') &&
        Date.now() - lastTs < 1200
      ) {
        return;
      }

      if (existing) {
        try {
          existing.close();
        } catch {}
        peersRef.current.delete(clientId);
      }
      pendingIceRef.current.delete(clientId);

      const offerId = ++offerSeqRef.current;
      lastOfferTsRef.current.set(clientId, Date.now());
      clientOfferIdRef.current.set(clientId, offerId);

      // Direct LAN candidates only for fastest, most reliable local connection
      const pc = new RTCPeerConnection({ iceServers: [] });
      peersRef.current.set(clientId, pc);

      for (const track of stream.getTracks()) {
        const sender = pc.addTrack(track, stream);
        if (track.kind === 'video') {
          try {
            const params = sender.getParameters();
            if (!params.encodings || params.encodings.length === 0) {
              params.encodings = [{}];
            }
            params.encodings[0].maxBitrate =
              streamProfile === 'motion' ? 3_500_000 : 6_000_000;
            params.degradationPreference =
              streamProfile === 'motion' ? 'maintain-framerate' : 'maintain-resolution';
            await sender.setParameters(params);
          } catch {}
        }
      }

      pc.onicecandidate = (ev) => {
        if (ev.candidate && peersRef.current.get(clientId) === pc) {
          sendRef.current({
            type: 'rtc_ice',
            targetId: clientId,
            offerId,
            candidate: ev.candidate,
          });
        }
      };

      pc.onconnectionstatechange = () => {
        if (
          pc.connectionState === 'failed' ||
          pc.connectionState === 'closed' ||
          pc.connectionState === 'disconnected'
        ) {
          if (peersRef.current.get(clientId) === pc) {
            peersRef.current.delete(clientId);
            pendingIceRef.current.delete(clientId);
          }
        }
      };

      const offer = await pc.createOffer();
      if (peersRef.current.get(clientId) !== pc) return;
      await pc.setLocalDescription(offer);
      sendRef.current({
        type: 'rtc_offer',
        targetId: clientId,
        offerId,
        sdp: pc.localDescription,
      });
    },
    [streamProfile]
  );

  const handleWsMessage = useCallback(
    async (msg: any) => {
      switch (msg.type) {
        case 'host_state':
          setHostState(msg.state);
          break;
        case 'audit_entry':
          setHostState((prev) =>
            prev
              ? { ...prev, auditLog: [msg.entry, ...prev.auditLog].slice(0, 100) }
              : prev
          );
          break;
        case 'relay_demand':
          setRelayActive(Boolean(msg.active));
          break;
        case 'relay_quality':
          if (msg.quality === 'fast' || msg.quality === 'bal' || msg.quality === 'hd') {
            relayQualityRef.current = msg.quality;
          }
          break;
        case 'tunnel_state':
          if (msg.tunnel) {
            setTunnelState(msg.tunnel);
            if (msg.tunnel.status === 'online') {
              setLinkTab('internet');
              loadInfo();
            } else if (msg.tunnel.status === 'off') {
              loadInfo();
            }
          }
          break;
        case 'rtc_request_stream':
          if (streamRef.current && msg.clientId) {
            await startOfferForClient(msg.clientId);
          }
          break;
        case 'rtc_answer': {
          const expectedOfferId = clientOfferIdRef.current.get(msg.fromId);
          if (msg.offerId && expectedOfferId && msg.offerId !== expectedOfferId) {
            return;
          }
          const pc = peersRef.current.get(msg.fromId);
          if (pc && msg.sdp) {
            await pc.setRemoteDescription(new RTCSessionDescription(msg.sdp));
            const queued = pendingIceRef.current.get(msg.fromId) || [];
            pendingIceRef.current.delete(msg.fromId);
            for (const cand of queued) {
              try {
                await pc.addIceCandidate(new RTCIceCandidate(cand));
              } catch {}
            }
          }
          break;
        }
        case 'rtc_ice': {
          const pc = peersRef.current.get(msg.fromId);
          if (pc && msg.candidate) {
            if (!pc.remoteDescription) {
              const list = pendingIceRef.current.get(msg.fromId) || [];
              list.push(msg.candidate);
              pendingIceRef.current.set(msg.fromId, list);
            } else {
              try {
                await pc.addIceCandidate(new RTCIceCandidate(msg.candidate));
              } catch {}
            }
          }
          break;
        }
        case 'rtc_stop_all':
          stopScreenShare();
          break;
      }
    },
    [loadInfo, startOfferForClient, stopScreenShare]
  );

  const { connected, send } = useWebSocketClient(handleWsMessage);
  const { sendBinary, getBufferedAmount } = useStreamSocket({
    enabled: streaming && relayActive,
    role: 'host',
  });
  sendRef.current = send;
  sendBinaryRef.current = sendBinary;
  getBufferedAmountRef.current = getBufferedAmount;

  useEffect(() => {
    if (streaming && previewVideoRef.current && streamRef.current) {
      previewVideoRef.current.srcObject = streamRef.current;
      previewVideoRef.current.play().catch(() => {});
    }
  }, [streaming]);

  // Instant Chrome Host Binary WebP Relay when phone needs immediate frames
  useEffect(() => {
    if (!streaming || !relayActive) return;

    let cancelled = false;
    let timer: number | null = null;
    if (!relayCanvasRef.current) {
      relayCanvasRef.current = document.createElement('canvas');
    }

    const encodeAndSend = () => {
      if (cancelled) return;
      const video = previewVideoRef.current;
      const canvas = relayCanvasRef.current;

      if (
        !video ||
        !canvas ||
        video.videoWidth === 0 ||
        video.videoHeight === 0 ||
        getBufferedAmountRef.current() > 24_000
      ) {
        timer = window.setTimeout(encodeAndSend, 45);
        return;
      }

      const q = relayQualityRef.current;
      const maxW = q === 'fast' ? 640 : q === 'hd' ? 1024 : 720;
      const webpQuality = q === 'fast' ? 0.48 : q === 'hd' ? 0.68 : 0.52;
      const scale = video.videoWidth > maxW ? maxW / video.videoWidth : 1;
      const targetW = Math.round(video.videoWidth * scale);
      const targetH = Math.round(video.videoHeight * scale);
      if (canvas.width !== targetW || canvas.height !== targetH) {
        canvas.width = targetW;
        canvas.height = targetH;
      }

      const ctx = canvas.getContext('2d');
      if (!ctx) {
        timer = window.setTimeout(encodeAndSend, 45);
        return;
      }
      ctx.drawImage(video, 0, 0, targetW, targetH);

      const started = performance.now();
      canvas.toBlob(
        (blob) => {
          if (cancelled) return;
          if (blob && getBufferedAmountRef.current() < 24_000) {
            sendBinaryRef.current(blob);
          }
          const elapsed = performance.now() - started;
          const nextDelay = Math.max(12, Math.round(45 - elapsed));
          timer = window.setTimeout(encodeAndSend, nextDelay);
        },
        'image/webp',
        webpQuality
      );
    };

    timer = window.setTimeout(encodeAndSend, 10);
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [relayActive, streaming]);

  useEffect(() => {
    loadInfo();
  }, [loadInfo]);

  useEffect(() => {
    if (connected) {
      send({ type: 'register_host' });
    }
  }, [connected, send]);

  const startScreenShare = async () => {
    try {
      const videoConstraints =
        streamProfile === 'motion'
          ? {
              frameRate: { ideal: 60, max: 60 },
              width: { ideal: 1366, max: 1920 },
            }
          : {
              frameRate: { ideal: 30, max: 30 },
              width: { ideal: 1920 },
            };

      const stream = await navigator.mediaDevices.getDisplayMedia({
        video: videoConstraints,
        audio: true,
      });

      const [videoTrack] = stream.getVideoTracks();
      if (videoTrack) {
        try {
          videoTrack.contentHint = streamProfile === 'motion' ? 'motion' : 'detail';
        } catch {}
        videoTrack.onended = () => stopScreenShare();
      }

      streamRef.current = stream;
      setStreaming(true);
      send({ type: 'host_stream_state', streaming: true });
    } catch {
      // User cancelled Chrome screen picker
    }
  };

  const togglePermission = (key: PermissionKey) => {
    if (!hostState) return;
    const next: PermissionsMap = {
      ...hostState.permissions,
      [key]: !hostState.permissions[key],
    };
    send({ type: 'set_permissions', permissions: next });
  };

  const rotatePin = async () => {
    await fetch('/api/host/rotate-pin', { method: 'POST' });
    await loadInfo(selectedIp);
  };

  const copyConnectUrl = async (url?: string | null) => {
    if (!url) return;
    await navigator.clipboard.writeText(url);
    setCopiedUrl(true);
    setTimeout(() => setCopiedUrl(false), 1500);
  };

  return (
    <div className="host-shell">
      <header className="topbar">
        <div className="brand-title">
          <span>REMOTE.LAPTOP</span>
          <span className="pill-tag">HOST STATION</span>
          <span className={`pill-tag ${connected ? 'live' : 'warn'}`}>
            {connected ? 'WS ONLINE' : 'WS RECONNECT'}
          </span>
          <span className={`pill-tag ${hostState?.isAdmin ? 'live' : 'warn'}`}>
            {hostState?.isAdmin ? 'ADMIN: ON' : 'STD USER (NO TASKMGR)'}
          </span>
        </div>

        <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, alignItems: 'center' }}>
          {serverInfo && serverInfo.interfaces.length > 0 && (
            <select
              className="btn btn-sm mono"
              value={selectedIp}
              onChange={(e) => {
                setSelectedIp(e.target.value);
                loadInfo(e.target.value);
              }}
              aria-label="LAN Interface"
            >
              {serverInfo.interfaces.map((iface) => (
                <option key={`${iface.name}-${iface.address}`} value={iface.address}>
                  {iface.address} ({iface.name})
                </option>
              ))}
            </select>
          )}

          <span className="pill-tag mono">
            <Smartphone size={12} /> {hostState?.remotes.length || 0} LINKED
          </span>

          {onSwitchPreviewRemote && (
            <button className="btn btn-sm" onClick={onSwitchPreviewRemote}>
              REMOTE VIEW
            </button>
          )}

          <button className="btn btn-sm" onClick={onToggleTheme}>
            {theme === 'light' ? 'INVERT: DARK' : 'INVERT: PAPER'}
          </button>

          <button
            className="btn btn-sm btn-accent"
            onClick={() => send({ type: 'revoke_all' })}
          >
            <ShieldAlert size={13} /> REVOKE ALL
          </button>
        </div>
      </header>

      <main className="host-grid">
        {/* LEFT COLUMN: PAIRING & DEVICES */}
        <section className="host-col-left">
          <div className="grid-block">
            <div className="block-head">
              <span className="block-title">00 // PHONE PAIRING GATE</span>
              <button className="btn btn-sm" onClick={rotatePin}>
                <RefreshCw size={12} /> ROTATE PIN
              </button>
            </div>

            {/* LAN / INTERNET TUNNEL SWITCHER */}
            <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', marginBottom: 12 }}>
              <button
                className={`btn btn-sm ${linkTab === 'lan' ? 'btn-invert' : ''}`}
                onClick={() => setLinkTab('lan')}
              >
                <Wifi size={12} /> LAN WI-FI
              </button>
              <button
                className={`btn btn-sm ${linkTab === 'internet' ? 'btn-invert' : ''}`}
                style={{ borderLeft: 'none' }}
                onClick={() => setLinkTab('internet')}
              >
                <Globe size={12} /> INTERNET{' '}
                {tunnelState?.status === 'online' ? '●' : ''}
              </button>
            </div>

            {linkTab === 'lan' ? (
              <>
                {serverInfo?.qrDataUrl && (
                  <div className="qr-frame" style={{ marginBottom: 12 }}>
                    <img src={serverInfo.qrDataUrl} alt="LAN pairing QR code" />
                  </div>
                )}

                <div style={{ display: 'flex', gap: 6, marginBottom: 12 }}>
                  <input
                    className="input-raw"
                    readOnly
                    value={serverInfo?.connectUrl || ''}
                    aria-label="LAN Connect URL"
                  />
                  <button
                    className="btn btn-sm"
                    onClick={() => copyConnectUrl(serverInfo?.connectUrl)}
                  >
                    <Copy size={12} /> {copiedUrl ? 'COPIED' : 'COPY'}
                  </button>
                </div>
              </>
            ) : (
              <div style={{ marginBottom: 12 }}>
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                    marginBottom: 10,
                  }}
                >
                  <span
                    className={`pill-tag ${
                      tunnelState?.status === 'online'
                        ? 'live'
                        : tunnelState?.status === 'error'
                        ? 'warn'
                        : ''
                    }`}
                  >
                    TUNNEL: {tunnelState?.status?.toUpperCase() || 'OFF'}
                  </span>

                  {tunnelState?.status === 'online' ||
                  tunnelState?.status === 'starting' ? (
                    <button
                      className="btn btn-sm btn-accent"
                      onClick={() => send({ type: 'host_tunnel_stop' })}
                    >
                      STOP TUNNEL
                    </button>
                  ) : (
                    <button
                      className="btn btn-sm btn-invert"
                      onClick={() => send({ type: 'host_tunnel_start' })}
                    >
                      START PUBLIC TUNNEL
                    </button>
                  )}
                </div>

                {tunnelState?.status === 'online' && serverInfo?.publicQrDataUrl && (
                  <>
                    <div className="qr-frame" style={{ marginBottom: 10 }}>
                      <img
                        src={serverInfo.publicQrDataUrl}
                        alt="Public Internet Tunnel QR code"
                      />
                    </div>
                    <div style={{ display: 'flex', gap: 6, marginBottom: 8 }}>
                      <input
                        className="input-raw"
                        readOnly
                        value={serverInfo.publicConnectUrl || ''}
                        aria-label="Public Tunnel URL"
                      />
                      <button
                        className="btn btn-sm"
                        onClick={() => copyConnectUrl(serverInfo.publicConnectUrl)}
                      >
                        <Copy size={12} /> {copiedUrl ? 'COPIED' : 'COPY'}
                      </button>
                    </div>
                    <div
                      className="mono"
                      style={{
                        fontSize: 10,
                        padding: 8,
                        border: 'var(--border)',
                        background: 'var(--surface)',
                      }}
                    >
                      TIP: USE &quot;MANUAL GATE&quot; BELOW WHEN LEAVING LAPTOP ON PUBLIC TUNNEL.
                    </div>
                  </>
                )}

                {tunnelState?.status === 'starting' && (
                  <div
                    className="mono"
                    style={{
                      padding: 12,
                      border: 'var(--border)',
                      background: 'var(--surface)',
                      fontSize: 11,
                    }}
                  >
                    ALLOCATING CLOUDFLARE HTTPS TUNNEL...
                  </div>
                )}

                {tunnelState?.status === 'error' && (
                  <div
                    className="mono"
                    style={{
                      padding: 10,
                      border: 'var(--border)',
                      background: 'var(--accent)',
                      color: '#0A0A0A',
                      fontSize: 11,
                      fontWeight: 700,
                    }}
                  >
                    {tunnelState.error || 'Tunnel error.'}
                  </div>
                )}

                {(!tunnelState || tunnelState.status === 'off') && (
                  <div
                    className="mono"
                    style={{
                      padding: 10,
                      border: 'var(--border)',
                      background: 'var(--surface)',
                      fontSize: 11,
                      color: 'var(--muted)',
                    }}
                  >
                    {tunnelState?.installed
                      ? 'Click START PUBLIC TUNNEL to access this laptop from 4G/5G or campus Wi-Fi.'
                      : 'cloudflared not detected yet. Run start-remote-internet.bat (auto-downloads binary) or `winget install Cloudflare.cloudflared`.'}
                  </div>
                )}
              </div>
            )}

            <div className="label-xs" style={{ marginBottom: 4 }}>
              ONE-TIME SESSION PIN
            </div>
            <div className="pin-display" style={{ marginBottom: 12 }}>
              {hostState?.pin || serverInfo?.pin || '------'}
            </div>

            <div className="label-xs" style={{ marginBottom: 6 }}>
              APPROVAL POLICY
            </div>
            <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 6 }}>
              <button
                className={`btn btn-sm ${
                  hostState?.approvalMode !== 'manual' ? 'btn-invert' : ''
                }`}
                onClick={() => send({ type: 'set_approval_mode', mode: 'auto_pin' })}
              >
                AUTO PIN
              </button>
              <button
                className={`btn btn-sm ${
                  hostState?.approvalMode === 'manual' ? 'btn-invert' : ''
                }`}
                onClick={() => send({ type: 'set_approval_mode', mode: 'manual' })}
              >
                MANUAL GATE
              </button>
            </div>
          </div>

          {hostState && hostState.pendingApprovals.length > 0 && (
            <div className="grid-block" style={{ background: 'var(--active)', color: '#0A0A0A' }}>
              <div className="block-head">
                <span className="block-title">INCOMING DEVICE REQUEST</span>
              </div>
              {hostState.pendingApprovals.map((req) => (
                <div
                  key={req.id}
                  style={{
                    border: '1px solid #0A0A0A',
                    padding: 10,
                    background: '#F3F3EE',
                    marginBottom: 8,
                  }}
                >
                  <div className="mono" style={{ fontWeight: 800, fontSize: 13 }}>
                    {req.deviceName}
                  </div>
                  <div className="mono" style={{ fontSize: 11, marginBottom: 8 }}>
                    IP: {req.ip}
                  </div>
                  <div style={{ display: 'flex', gap: 6 }}>
                    <button
                      className="btn btn-sm btn-invert"
                      style={{ flex: 1 }}
                      onClick={() =>
                        send({ type: 'approve_client', clientId: req.id, allow: true })
                      }
                    >
                      ALLOW ACCESS
                    </button>
                    <button
                      className="btn btn-sm btn-accent"
                      onClick={() =>
                        send({ type: 'approve_client', clientId: req.id, allow: false })
                      }
                    >
                      DENY
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}

          <div className="grid-block">
            <div className="block-head">
              <span className="block-title">CONNECTED PHONES</span>
              <span className="mono" style={{ fontSize: 11 }}>
                {hostState?.remotes.length || 0} ACTIVE
              </span>
            </div>

            {!hostState || hostState.remotes.length === 0 ? (
              <div className="mono" style={{ fontSize: 12, color: 'var(--muted)' }}>
                NO DEVICE LINKED. SCAN QR OR OPEN THE URL ON PHONE CHROME.
              </div>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {hostState.remotes.map((rem) => (
                  <div
                    key={rem.id}
                    style={{
                      border: 'var(--border)',
                      padding: 10,
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 8,
                    }}
                  >
                    <div>
                      <div className="mono" style={{ fontWeight: 700, fontSize: 13 }}>
                        {rem.deviceName}
                      </div>
                      <div className="mono" style={{ fontSize: 11, color: 'var(--muted)' }}>
                        {rem.ip}
                      </div>
                    </div>
                    <button
                      className="btn btn-sm btn-accent"
                      onClick={() => send({ type: 'kick_client', clientId: rem.id })}
                    >
                      KICK
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          <div className="grid-block" style={{ flex: 1 }}>
            <div className="block-head">
              <span className="block-title">TRUSTED DEVICES (COOKIES)</span>
              <span className="mono" style={{ fontSize: 11 }}>
                {hostState?.trustedDevices?.length || 0} SAVED
              </span>
            </div>

            {!hostState || !hostState.trustedDevices || hostState.trustedDevices.length === 0 ? (
              <div className="mono" style={{ fontSize: 11, color: 'var(--muted)' }}>
                NO SAVED DEVICES YET. ONCE PAIRED, PHONES RECONNECT AUTOMATICALLY WITHOUT PIN.
              </div>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {hostState.trustedDevices.map((td) => (
                  <div
                    key={td.id}
                    style={{
                      border: 'var(--border)',
                      padding: 8,
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 8,
                    }}
                  >
                    <div style={{ minWidth: 0 }}>
                      <div className="mono" style={{ fontWeight: 700, fontSize: 12 }}>
                        {td.deviceName}
                      </div>
                      <div className="mono" style={{ fontSize: 10, color: 'var(--muted)' }}>
                        {td.ip} · {new Date(td.lastSeen).toLocaleTimeString()}
                      </div>
                    </div>
                    <button
                      className="btn btn-xs btn-accent"
                      onClick={() => send({ type: 'revoke_trusted_device', id: td.id })}
                    >
                      REVOKE
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </section>

        {/* RIGHT COLUMN: STREAM, PERMISSIONS, AUDIT */}
        <section className="host-col-right">
          {/* 01 WEBRTC SCREEN SHARE */}
          <div className="grid-block">
            <div className="block-head">
              <span className="block-title">
                01 // CHROME WEBRTC SCREEN ACCESS (LOW LATENCY)
              </span>
              <span className={`pill-tag ${streaming ? 'live' : ''}`}>
                {streaming ? 'STREAMING LIVE' : 'STANDBY (BINARY SNAP READY)'}
              </span>
            </div>

            <div
              style={{
                display: 'flex',
                flexWrap: 'wrap',
                gap: 8,
                alignItems: 'center',
                marginBottom: 12,
              }}
            >
              {!streaming ? (
                <button className="btn btn-invert" onClick={startScreenShare}>
                  <Monitor size={14} /> GRANT SCREEN ACCESS (WEBRTC)
                </button>
              ) : (
                <button className="btn btn-accent" onClick={stopScreenShare}>
                  <StopCircle size={14} /> STOP SCREEN STREAM
                </button>
              )}

              <button
                className={`btn btn-sm ${streamProfile === 'motion' ? 'btn-active' : ''}`}
                onClick={() => setStreamProfile('motion')}
              >
                60FPS MOTION
              </button>
              <button
                className={`btn btn-sm ${streamProfile === 'crisp' ? 'btn-active' : ''}`}
                onClick={() => setStreamProfile('crisp')}
              >
                CRISP DETAIL
              </button>
            </div>

            <div
              style={{
                display: 'grid',
                gridTemplateColumns: streaming ? '240px 1fr' : '1fr',
                gap: 12,
                alignItems: 'start',
              }}
            >
              {streaming && (
                <video
                  ref={previewVideoRef}
                  autoPlay
                  muted
                  playsInline
                  style={{
                    width: '100%',
                    border: 'var(--border)',
                    background: '#000',
                    display: 'block',
                  }}
                />
              )}
              <div className="mono" style={{ fontSize: 12, color: 'var(--muted)' }}>
                {streaming
                  ? 'Chrome is capturing your screen and streaming via direct LAN WebRTC. Binary Native Snap remains ready as automatic fallback.'
                  : 'Click "GRANT SCREEN ACCESS" for 60fps WebRTC streaming. Even without WebRTC, your phone automatically displays a smooth Binary Native screen stream + Pad & Phone Keyboard.'}
              </div>
            </div>
          </div>

          {/* 02 PERMISSIONS MATRIX */}
          <div className="grid-block">
            <div className="block-head">
              <span className="block-title">02 // ACCESS PERMISSIONS</span>
              <span className="label-xs">ENFORCED SERVER-SIDE IN REAL TIME</span>
            </div>

            <div className="perm-matrix perm-matrix-2">
              {PERMISSION_LABELS.map((item) => {
                const enabled = hostState ? hostState.permissions[item.key] : true;
                return (
                  <div
                    key={item.key}
                    className={`perm-cell ${enabled ? 'enabled' : ''}`}
                  >
                    <div>
                      <div className="mono" style={{ fontWeight: 800, fontSize: 13 }}>
                        {item.title}
                      </div>
                      <div className="mono" style={{ fontSize: 11, color: 'var(--muted)' }}>
                        {item.desc}
                      </div>
                    </div>
                    <button
                      className={`btn btn-sm ${enabled ? 'btn-active' : ''}`}
                      onClick={() => togglePermission(item.key)}
                    >
                      {enabled ? 'GRANTED' : 'BLOCKED'}
                    </button>
                  </div>
                );
              })}
            </div>
          </div>

          {/* 03 AUDIT LOG */}
          <div className="grid-block" style={{ flex: 1 }}>
            <div className="block-head">
              <span className="block-title">
                <Activity size={13} style={{ verticalAlign: 'middle', marginRight: 6 }} />
                03 // LIVE COMMAND AUDIT LOG
              </span>
              <span className="label-xs">LAST 100 EVENTS</span>
            </div>

            <div className="audit-list">
              {!hostState || hostState.auditLog.length === 0 ? (
                <div style={{ padding: 12, color: 'var(--muted)' }}>
                  WAITING FOR EVENTS...
                </div>
              ) : (
                hostState.auditLog.map((entry) => (
                  <div
                    key={entry.id}
                    className={`audit-row ${entry.allowed ? '' : 'denied'}`}
                  >
                    <span>{new Date(entry.ts).toLocaleTimeString()}</span>
                    <span style={{ fontWeight: 700, overflow: 'hidden', textOverflow: 'ellipsis' }}>
                      {entry.source}
                    </span>
                    <span style={{ fontWeight: 700 }}>{entry.action}</span>
                    <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {entry.detail}
                    </span>
                  </div>
                ))
              )}
            </div>
          </div>
        </section>
      </main>
    </div>
  );
}
