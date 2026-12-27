import { computePlayoutTargetsMs } from './inputMath';
import {
  decodeHostPacket,
  encodeAudioConfig,
  encodeRequestKeyframe,
  type HostPacket,
} from './protocol';

export { computePlayoutTargetsMs };

export type SmoothMode = 'smooth' | 'responsive';

export interface RtcStatsSnapshot {
  fps: number;
  kbps: number;
  rttMs: number;
  width: number;
  height: number;
  bytesDelta: number;
  lossPct: number;
  jitterMs: number;
  decodeMs: number;
  framesDropped: number;
}

export interface RtcRemoteClientOptions {
  secret: string;
  deviceLabel: string;
  deviceId: string;
  reqId: string;
  videoEl: HTMLVideoElement;
  audioEl: HTMLAudioElement;
  canvas: HTMLCanvasElement;
  isWan?: boolean;
  smoothMode?: SmoothMode;
  lipSyncMs?: number;
  onConnected: (desktopW: number, desktopH: number) => void;
  onAudioTrack?: () => void;
  onAudioAutoplayBlocked?: () => void;
  onMediaPlay?: () => void;
  onMediaPause?: () => void;
  onControlPacket: (pkt: NonNullable<HostPacket>) => void;
  onStats: (snap: RtcStatsSnapshot) => void;
  onFallbackToWs: () => void;
  onDisconnected: () => void;
}

export class RtcRemoteClient {
  private pc: RTCPeerConnection | null = null;
  private videoReceiver: RTCRtpReceiver | null = null;
  private audioReceiver: RTCRtpReceiver | null = null;
  private ctrlDc: RTCDataChannel | null = null;
  private inputDc: RTCDataChannel | null = null;
  private videoEl: HTMLVideoElement;
  private audioEl: HTMLAudioElement;
  private canvas: HTMLCanvasElement;
  private opts: RtcRemoteClientOptions;
  private isWan: boolean;
  private smoothMode: SmoothMode;
  private lipSyncMs = 0;
  private audioHintApplied = false;
  private destroyed = false;
  private connected = false;
  private fellBack = false;
  private hasAudio = false;
  private audioEnabled = false;
  private mediaSessionBound = false;
  private statsWanted = false;
  private watchdogTimer: number | null = null;
  private disconnectedTimer: number | null = null;
  private ctrlCloseTimer: number | null = null;
  private statsTimer: number | null = null;
  private rvfcHandle: number | null = null;
  private fpsCounter = 0;
  private lastBytesReceived = 0;
  private lastPacketsReceived = 0;
  private lastPacketsLost = 0;
  private lastJitterDelay = 0;
  private lastJitterEmitted = 0;
  private lastDecodeTime = 0;
  private lastFramesDecoded = 0;
  private lastFramesDropped = 0;
  private lastStatsAt = 0;
  private lastRttMs = 20;

  constructor(opts: RtcRemoteClientOptions) {
    this.opts = opts;
    this.videoEl = opts.videoEl;
    this.audioEl = opts.audioEl;
    this.canvas = opts.canvas;
    this.isWan = Boolean(opts.isWan);
    this.smoothMode = opts.smoothMode ?? 'smooth';
    this.lipSyncMs = Math.max(-100, Math.min(100, Math.round(opts.lipSyncMs ?? 0)));
  }

  private applyReceiverHint(recv: RTCRtpReceiver | null, targetMs: number | null): void {
    const r = recv as (RTCRtpReceiver & {
      playoutDelayHint?: number;
      jitterBufferTarget?: number | null;
    }) | null;
    if (!r) return;
    try {
      if (targetMs === null) {
        if ('jitterBufferTarget' in r) r.jitterBufferTarget = null;
        if ('playoutDelayHint' in r) r.playoutDelayHint = undefined;
      } else {
        if ('jitterBufferTarget' in r) r.jitterBufferTarget = targetMs;
        if ('playoutDelayHint' in r) r.playoutDelayHint = targetMs / 1000;
      }
    } catch {}
  }

  private applyPlayoutHints(): void {
    const { videoMs, audioMs } = computePlayoutTargetsMs(
      this.smoothMode,
      this.isWan,
      this.lipSyncMs
    );
    this.applyReceiverHint(this.videoReceiver, videoMs);
    if (audioMs !== null) {
      this.applyReceiverHint(this.audioReceiver, audioMs);
      this.audioHintApplied = true;
    } else if (this.audioHintApplied) {
      this.applyReceiverHint(this.audioReceiver, null);
      this.audioHintApplied = false;
    }
  }

  public setSmoothMode(mode: SmoothMode): void {
    this.smoothMode = mode;
    if (!this.destroyed) {
      this.applyPlayoutHints();
    }
  }

  public setLipSyncMs(ms: number): void {
    this.lipSyncMs = Math.max(-100, Math.min(100, Math.round(Number.isFinite(ms) ? ms : 0)));
    if (!this.destroyed) {
      this.applyPlayoutHints();
    }
  }

  public hasAudioTrack(): boolean {
    return this.hasAudio && !this.destroyed;
  }

  public setStatsActive(active: boolean): void {
    this.statsWanted = active;
    if (this.destroyed) return;
    if (active && this.connected) {
      if (this.statsTimer === null) this.startStatsLoop();
      if (this.rvfcHandle === null && this.videoEl.srcObject) this.startVideoFrameCounter();
    } else {
      if (this.statsTimer !== null) {
        clearInterval(this.statsTimer);
        this.statsTimer = null;
      }
      const v = this.videoEl as HTMLVideoElement & {
        cancelVideoFrameCallback?: (id: number) => void;
      };
      if (this.rvfcHandle !== null && typeof v.cancelVideoFrameCallback === 'function') {
        try {
          v.cancelVideoFrameCallback(this.rvfcHandle);
        } catch {}
        this.rvfcHandle = null;
      }
    }
  }

  private bindMediaSession(): void {
    if (this.mediaSessionBound || typeof navigator === 'undefined' || !('mediaSession' in navigator)) {
      return;
    }
    try {
      navigator.mediaSession.metadata = new MediaMetadata({
        title: 'REMOTE.LAPTOP',
        artist: 'WebRTC Opus Audio',
      });
      navigator.mediaSession.setActionHandler('play', () => this.opts.onMediaPlay?.());
      navigator.mediaSession.setActionHandler('pause', () => this.opts.onMediaPause?.());
      navigator.mediaSession.setActionHandler('stop', () => this.opts.onMediaPause?.());
      this.mediaSessionBound = true;
    } catch {}
  }

  public async resumeAudio(): Promise<boolean> {
    if (this.destroyed || !this.audioEnabled || !this.audioEl.srcObject) return false;
    this.audioEl.muted = false;
    try {
      await this.audioEl.play();
      try {
        if ('mediaSession' in navigator) navigator.mediaSession.playbackState = 'playing';
      } catch {}
      return true;
    } catch {
      this.opts.onAudioAutoplayBlocked?.();
      return false;
    }
  }

  public async setAudioEnabled(enabled: boolean): Promise<void> {
    this.audioEnabled = enabled;
    this.sendControl(encodeAudioConfig(enabled));
    this.audioEl.muted = !enabled;
    if (enabled && this.audioEl.srcObject) {
      this.bindMediaSession();
      try {
        await this.audioEl.play();
        try {
          if ('mediaSession' in navigator) navigator.mediaSession.playbackState = 'playing';
        } catch {}
      } catch {
        this.opts.onAudioAutoplayBlocked?.();
      }
    } else {
      try {
        this.audioEl.pause();
      } catch {}
      try {
        if ('mediaSession' in navigator) navigator.mediaSession.playbackState = 'paused';
      } catch {}
    }
  }

  public isConnected(): boolean {
    return this.connected && !this.destroyed;
  }

  public isControlOpen(): boolean {
    return this.ctrlDc !== null && this.ctrlDc.readyState === 'open';
  }

  public sendFast(buf: ArrayBuffer): boolean {
    if (this.destroyed) return false;
    if (this.inputDc && this.inputDc.readyState === 'open') {
      try {
        this.inputDc.send(buf);
        return true;
      } catch {}
    }
    return this.sendControl(buf);
  }

  public sendControl(buf: ArrayBuffer): boolean {
    if (this.destroyed) return false;
    if (this.ctrlDc && this.ctrlDc.readyState === 'open') {
      try {
        this.ctrlDc.send(buf);
        return true;
      } catch {}
    }
    return false;
  }

  private triggerFallback(): void {
    if (this.destroyed || this.fellBack || this.connected) return;
    this.fellBack = true;
    this.destroy();
    this.opts.onFallbackToWs();
  }

  public async start(): Promise<void> {
    if (this.destroyed || typeof RTCPeerConnection !== 'function') {
      this.triggerFallback();
      return;
    }

    let iceServers: RTCIceServer[] = [];
    try {
      const ac = new AbortController();
      const t = window.setTimeout(() => ac.abort(), 400);
      const cfgRes = await fetch(
        `/api/rtc/config?token=${encodeURIComponent(this.opts.secret)}`,
        { signal: ac.signal }
      );
      window.clearTimeout(t);
      if (cfgRes.ok) {
        const cfg = (await cfgRes.json()) as { ice_servers?: RTCIceServer[] };
        if (Array.isArray(cfg.ice_servers)) iceServers = cfg.ice_servers;
      }
    } catch {}

    if (this.destroyed) return;
    const pc = new RTCPeerConnection({
      iceServers,
      bundlePolicy: 'max-bundle',
    });
    this.pc = pc;

    const tx = pc.addTransceiver('video', { direction: 'recvonly' });
    pc.addTransceiver('audio', { direction: 'recvonly' });
    try {
      this.videoEl.disablePictureInPicture = true;
      this.videoEl.setAttribute('disableRemotePlayback', '');
    } catch {}
    try {
      const caps = RTCRtpReceiver.getCapabilities?.('video');
      if (caps && caps.codecs && typeof tx.setCodecPreferences === 'function') {
        const h264 = caps.codecs.filter((c) => c.mimeType.toLowerCase() === 'video/h264');
        const others = caps.codecs.filter((c) => c.mimeType.toLowerCase() !== 'video/h264');
        if (h264.length > 0) {
          // Prefer Constrained Baseline (0-frame DPB reorder on MediaTek/Android) over Main/High
          h264.sort((a, b) => {
            const sa = a.sdpFmtpLine || '';
            const sb = b.sdpFmtpLine || '';
            const score = (s: string) =>
              (s.includes('42e0') ? 4 : s.includes('4d') ? 3 : s.includes('64') ? 2 : 1) +
              (s.includes('packetization-mode=1') ? 10 : 0);
            return score(sb) - score(sa);
          });
          tx.setCodecPreferences([...h264, ...others]);
        }
      }
    } catch {}

    const ctrl = pc.createDataChannel('ctrl', { ordered: true });
    ctrl.binaryType = 'arraybuffer';
    this.ctrlDc = ctrl;
    ctrl.onmessage = (ev) => {
      if (this.destroyed || !(ev.data instanceof ArrayBuffer)) return;
      const pkt = decodeHostPacket(ev.data);
      if (pkt) this.opts.onControlPacket(pkt);
    };
    ctrl.onclose = () => {
      if (this.destroyed || !this.connected || this.ctrlCloseTimer !== null) return;
      this.ctrlCloseTimer = window.setTimeout(() => {
        this.ctrlCloseTimer = null;
        if (!this.destroyed && this.connected && this.ctrlDc?.readyState !== 'open') {
          this.destroy();
          this.opts.onDisconnected();
        }
      }, 2500);
    };

    const input = pc.createDataChannel('input', { ordered: false, maxRetransmits: 0 });
    input.binaryType = 'arraybuffer';
    this.inputDc = input;

    pc.ontrack = (ev) => {
      if (this.destroyed) return;
      if (ev.track.kind === 'audio') {
        const aStream = new MediaStream([ev.track]);
        this.audioEl.srcObject = aStream;
        this.audioEl.muted = !this.audioEnabled;
        this.audioEl.autoplay = true;
        this.audioEl.setAttribute('playsinline', 'true');
        this.hasAudio = true;
        this.audioReceiver = ev.receiver;
        this.applyPlayoutHints();
        this.opts.onAudioTrack?.();
        if (this.audioEnabled) {
          this.bindMediaSession();
          void this.audioEl.play().catch(() => {
            this.opts.onAudioAutoplayBlocked?.();
          });
        }
        return;
      }
      const stream = ev.streams && ev.streams[0] ? ev.streams[0] : new MediaStream([ev.track]);
      this.videoEl.srcObject = stream;
      this.videoEl.muted = true;
      this.videoEl.playsInline = true;
      this.videoEl.autoplay = true;
      this.videoEl.style.display = 'block';
      this.canvas.style.display = 'none';
      void this.videoEl.play().catch(() => {});

      this.videoReceiver = ev.receiver;
      this.applyPlayoutHints();

      if (this.statsWanted && this.connected) {
        this.startVideoFrameCounter();
      }
    };

    pc.oniceconnectionstatechange = () => {
      if (this.destroyed) return;
      const st = pc.iceConnectionState;
      if (st === 'connected' || st === 'completed') {
        const recoveredFromDrop = this.disconnectedTimer !== null;
        if (this.disconnectedTimer !== null) {
          clearTimeout(this.disconnectedTimer);
          this.disconnectedTimer = null;
        }
        if (recoveredFromDrop) {
          this.sendControl(encodeRequestKeyframe());
        }
        if (!this.connected) {
          this.connected = true;
          if (this.watchdogTimer !== null) {
            clearTimeout(this.watchdogTimer);
            this.watchdogTimer = null;
          }
          if (this.statsWanted) {
            this.startStatsLoop();
            if (this.rvfcHandle === null && this.videoEl.srcObject) {
              this.startVideoFrameCounter();
            }
          }
        }
      } else if (st === 'failed') {
        if (this.disconnectedTimer !== null) {
          clearTimeout(this.disconnectedTimer);
          this.disconnectedTimer = null;
        }
        if (!this.connected) this.triggerFallback();
        else {
          this.destroy();
          this.opts.onDisconnected();
        }
      } else if (st === 'disconnected') {
        if (this.connected && this.disconnectedTimer === null) {
          this.disconnectedTimer = window.setTimeout(() => {
            this.disconnectedTimer = null;
            if (!this.destroyed && this.pc?.iceConnectionState === 'disconnected') {
              this.destroy();
              this.opts.onDisconnected();
            }
          }, this.isWan ? 16000 : 12000);
        }
      } else if (st === 'closed') {
        if (this.connected) {
          this.destroy();
          this.opts.onDisconnected();
        }
      }
    };

    pc.onconnectionstatechange = () => {
      if (this.destroyed) return;
      if (pc.connectionState === 'failed' && this.connected) {
        this.destroy();
        this.opts.onDisconnected();
      }
    };

    this.watchdogTimer = window.setTimeout(() => {
      if (!this.connected && !this.destroyed) {
        this.triggerFallback();
      }
    }, this.isWan ? 8000 : 5000);

    try {
      const offer = await pc.createOffer();
      if (this.destroyed) return;
      await pc.setLocalDescription(offer);
      await this.waitForIceGathering(pc, 450);
      if (this.destroyed) return;

      const localSdp = pc.localDescription?.sdp;
      if (!localSdp) {
        this.triggerFallback();
        return;
      }

      const url = `/api/rtc/offer?token=${encodeURIComponent(this.opts.secret)}&device=${encodeURIComponent(this.opts.deviceLabel)}&device_id=${encodeURIComponent(this.opts.deviceId)}&req_id=${encodeURIComponent(this.opts.reqId)}`;
      const res = await fetch(url, {
        method: 'POST',
        headers: { 'Content-Type': 'application/sdp' },
        body: localSdp,
      });

      if (this.destroyed) return;
      if (!res.ok) {
        this.triggerFallback();
        return;
      }

      const data = (await res.json()) as { sdp?: string; desktop_w?: number; desktop_h?: number };
      if (!data.sdp) {
        this.triggerFallback();
        return;
      }

      await pc.setRemoteDescription({ type: 'answer', sdp: data.sdp });
      if (this.destroyed) return;

      const notifyConnected = () => {
        if (this.destroyed) return;
        this.opts.onConnected(data.desktop_w || 0, data.desktop_h || 0);
      };
      if (ctrl.readyState === 'open') {
        notifyConnected();
      } else {
        ctrl.addEventListener('open', notifyConnected, { once: true });
      }
    } catch {
      this.triggerFallback();
    }
  }

  private waitForIceGathering(pc: RTCPeerConnection, timeoutMs: number): Promise<void> {
    if (pc.iceGatheringState === 'complete') return Promise.resolve();
    return new Promise((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        pc.removeEventListener('icegatheringstatechange', onState);
        resolve();
      };
      const onState = () => {
        if (pc.iceGatheringState === 'complete') finish();
      };
      const timer = window.setTimeout(finish, timeoutMs);
      pc.addEventListener('icegatheringstatechange', onState);
    });
  }

  private startVideoFrameCounter(): void {
    const v = this.videoEl as HTMLVideoElement & {
      requestVideoFrameCallback?: (cb: () => void) => number;
      cancelVideoFrameCallback?: (id: number) => void;
    };
    if (typeof v.requestVideoFrameCallback !== 'function') return;
    const tick = () => {
      if (this.destroyed) return;
      this.fpsCounter++;
      this.rvfcHandle = v.requestVideoFrameCallback!(tick);
    };
    this.rvfcHandle = v.requestVideoFrameCallback(tick);
  }

  private startStatsLoop(): void {
    if (this.statsTimer !== null) clearInterval(this.statsTimer);
    this.lastStatsAt = performance.now();
    this.statsTimer = window.setInterval(async () => {
      if (this.destroyed || !this.pc) return;
      try {
        const stats = await this.pc.getStats();
        let bytes = this.lastBytesReceived;
        let pktsRecv = this.lastPacketsReceived;
        let pktsLost = this.lastPacketsLost;
        let jbDelay = this.lastJitterDelay;
        let jbEmit = this.lastJitterEmitted;
        let decTime = this.lastDecodeTime;
        let framesDec = this.lastFramesDecoded;
        let framesDrop = this.lastFramesDropped;
        let framesFps = this.fpsCounter;
        let w = this.videoEl.videoWidth || 0;
        let h = this.videoEl.videoHeight || 0;
        let rtt = this.lastRttMs;

        stats.forEach((report) => {
          if (report.type === 'inbound-rtp' && report.kind === 'video') {
            if (typeof report.bytesReceived === 'number') bytes = report.bytesReceived;
            if (typeof report.packetsReceived === 'number') pktsRecv = report.packetsReceived;
            if (typeof report.packetsLost === 'number') pktsLost = report.packetsLost;
            if (typeof report.jitterBufferDelay === 'number') jbDelay = report.jitterBufferDelay;
            if (typeof report.jitterBufferEmittedCount === 'number') jbEmit = report.jitterBufferEmittedCount;
            if (typeof report.totalDecodeTime === 'number') decTime = report.totalDecodeTime;
            if (typeof report.framesDecoded === 'number') framesDec = report.framesDecoded;
            if (typeof report.framesDropped === 'number') framesDrop = report.framesDropped;
            if (typeof report.frameWidth === 'number' && report.frameWidth > 0) w = report.frameWidth;
            if (typeof report.frameHeight === 'number' && report.frameHeight > 0) h = report.frameHeight;
            if (typeof report.framesPerSecond === 'number' && framesFps === 0) {
              framesFps = Math.round(report.framesPerSecond);
            }
          } else if (report.type === 'candidate-pair' && report.state === 'succeeded') {
            if (typeof report.currentRoundTripTime === 'number' && report.currentRoundTripTime > 0) {
              rtt = Math.max(1, Math.round(report.currentRoundTripTime * 1000));
            }
          }
        });

        const now = performance.now();
        const dtSec = Math.max(0.25, (now - this.lastStatsAt) / 1000);
        const bytesDelta = Math.max(0, bytes - this.lastBytesReceived);
        const recvDelta = Math.max(0, pktsRecv - this.lastPacketsReceived);
        const lostDelta = Math.max(0, pktsLost - this.lastPacketsLost);
        const jbDelayDelta = Math.max(0, jbDelay - this.lastJitterDelay);
        const jbEmitDelta = Math.max(0, jbEmit - this.lastJitterEmitted);
        const decTimeDelta = Math.max(0, decTime - this.lastDecodeTime);
        const decFramesDelta = Math.max(0, framesDec - this.lastFramesDecoded);
        const jitterMs = jbEmitDelta > 0 ? (jbDelayDelta / jbEmitDelta) * 1000 : 0;
        const decodeMs = decFramesDelta > 0 ? (decTimeDelta / decFramesDelta) * 1000 : 0;
        const lossPct =
          recvDelta + lostDelta > 0 ? Math.min(100, (lostDelta / (recvDelta + lostDelta)) * 100) : 0;
        const kbps = Math.round((bytesDelta * 8) / 1000 / dtSec);
        this.lastBytesReceived = bytes;
        this.lastPacketsReceived = pktsRecv;
        this.lastPacketsLost = pktsLost;
        this.lastJitterDelay = jbDelay;
        this.lastJitterEmitted = jbEmit;
        this.lastDecodeTime = decTime;
        this.lastFramesDecoded = framesDec;
        this.lastFramesDropped = framesDrop;
        this.lastStatsAt = now;
        this.lastRttMs = rtt;
        this.fpsCounter = 0;

        this.opts.onStats({
          fps: framesFps,
          kbps,
          rttMs: rtt,
          width: w,
          height: h,
          bytesDelta,
          lossPct,
          jitterMs,
          decodeMs,
          framesDropped: framesDrop,
        });
      } catch {}
    }, 1000);
  }

  public destroy(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    this.connected = false;
    if (this.watchdogTimer !== null) {
      clearTimeout(this.watchdogTimer);
      this.watchdogTimer = null;
    }
    if (this.disconnectedTimer !== null) {
      clearTimeout(this.disconnectedTimer);
      this.disconnectedTimer = null;
    }
    if (this.ctrlCloseTimer !== null) {
      clearTimeout(this.ctrlCloseTimer);
      this.ctrlCloseTimer = null;
    }
    if (this.statsTimer !== null) {
      clearInterval(this.statsTimer);
      this.statsTimer = null;
    }
    const v = this.videoEl as HTMLVideoElement & {
      cancelVideoFrameCallback?: (id: number) => void;
    };
    if (this.rvfcHandle !== null && typeof v.cancelVideoFrameCallback === 'function') {
      try {
        v.cancelVideoFrameCallback(this.rvfcHandle);
      } catch {}
      this.rvfcHandle = null;
    }
    try {
      this.ctrlDc?.close();
    } catch {}
    try {
      this.inputDc?.close();
    } catch {}
    this.ctrlDc = null;
    this.inputDc = null;
    try {
      this.pc?.close();
    } catch {}
    this.pc = null;
    this.videoReceiver = null;
    this.audioReceiver = null;
    this.audioHintApplied = false;
    try {
      this.videoEl.srcObject = null;
    } catch {}
    try {
      this.audioEl.pause();
      this.audioEl.srcObject = null;
    } catch {}
    try {
      this.audioEl.pause();
      this.audioEl.srcObject = null;
    } catch {}
    this.hasAudio = false;
    this.videoEl.style.display = 'none';
    this.canvas.style.display = 'block';
  }
}

