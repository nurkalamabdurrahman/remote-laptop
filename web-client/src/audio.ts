const RING_CAPACITY = 48000; // 2.0s @ 24 kHz mono
const MAX_WATER = 19200; // 800ms: hard-trim back to prebuffer target

function buildSilentWavUrl(): string {
  // 1-second 8 kHz 8-bit mono silent WAV (value 128 = 0 amplitude) to keep Chrome background media wake-lock alive
  const sampleRate = 8000;
  const numSamples = 8000;
  const buf = new ArrayBuffer(44 + numSamples);
  const dv = new DataView(buf);
  const writeStr = (off: number, s: string) => {
    for (let i = 0; i < s.length; i++) dv.setUint8(off + i, s.charCodeAt(i));
  };
  writeStr(0, 'RIFF');
  dv.setUint32(4, 36 + numSamples, true);
  writeStr(8, 'WAVE');
  writeStr(12, 'fmt ');
  dv.setUint32(16, 16, true);
  dv.setUint16(20, 1, true); // PCM
  dv.setUint16(22, 1, true); // mono
  dv.setUint32(24, sampleRate, true);
  dv.setUint32(28, sampleRate, true);
  dv.setUint16(32, 1, true);
  dv.setUint16(34, 8, true);
  writeStr(36, 'data');
  dv.setUint32(40, numSamples, true);
  new Uint8Array(buf, 44).fill(128);
  return URL.createObjectURL(new Blob([buf], { type: 'audio/wav' }));
}

const WORKLET_CODE = `
class RemoteAudioRingProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.cap = ${RING_CAPACITY};
    this.buf = new Float32Array(this.cap);
    this.r = 0;
    this.w = 0;
    this.count = 0;
    this.inRate = 24000;
    this.phase = 0;
    this.last = 0;
    this.buffering = true;
    this.basePrebuffer = 4320;
    this.prebuffer = 4320;
    this.resumeTarget = 2400;
    this.hadUnderrun = false;
    this.cleanFrames = 0;
    this.fade = 0;

    this.port.onmessage = (ev) => {
      const msg = ev.data;
      if (!msg) return;
      if (msg.type === 'reset') {
        this.r = 0;
        this.w = 0;
        this.count = 0;
        this.phase = 0;
        this.last = 0;
        this.buffering = true;
        this.hadUnderrun = false;
        this.cleanFrames = 0;
        this.prebuffer = this.basePrebuffer;
        this.fade = 0;
      } else if (msg.type === 'config') {
        if (typeof msg.prebuffer === 'number' && msg.prebuffer > 0) {
          this.basePrebuffer = Math.min(9600, Math.max(2400, Math.round(msg.prebuffer)));
          this.prebuffer = Math.max(this.prebuffer, this.basePrebuffer);
          this.resumeTarget = Math.min(this.prebuffer, 2400);
        }
      } else if (msg.type === 'pcm' && msg.samples instanceof Float32Array) {
        if (msg.sampleRate) this.inRate = msg.sampleRate;
        const src = msg.samples;
        for (let i = 0; i < src.length; i++) {
          this.buf[this.w] = src[i];
          this.w = (this.w + 1) % this.cap;
          if (this.count < this.cap) {
            this.count++;
          } else {
            this.r = (this.r + 1) % this.cap;
          }
        }
        if (this.count > ${MAX_WATER}) {
          const drop = this.count - this.prebuffer;
          if (drop > 0) {
            this.r = (this.r + drop) % this.cap;
            this.count = this.prebuffer;
            this.phase = 0;
          }
        }
      }
    };
  }

  process(_inputs, outputs) {
    const out = outputs[0]?.[0];
    if (!out) return true;

    if (this.buffering) {
      const target = this.hadUnderrun ? this.resumeTarget : this.prebuffer;
      if (this.count >= target) {
        this.buffering = false;
        this.fade = 64;
      } else {
        for (let i = 0; i < out.length; i++) {
          this.last *= 0.92;
          out[i] = this.last;
        }
        return true;
      }
    }

    const baseRatio = this.inRate / sampleRate;
    const lowWater = this.prebuffer * 0.45;
    const highWater = this.prebuffer + 4800;
    const ratio =
      this.count > highWater
        ? baseRatio * 1.03
        : this.count < lowWater
          ? baseRatio * 0.96
          : baseRatio;

    let underrunHere = false;
    for (let i = 0; i < out.length; i++) {
      if (this.count <= 1) {
        this.buffering = true;
        this.hadUnderrun = true;
        underrunHere = true;
        this.prebuffer = Math.min(9600, this.prebuffer + 960);
        this.resumeTarget = Math.min(this.prebuffer, 2400);
        this.cleanFrames = 0;
        this.last *= 0.92;
        out[i] = this.last;
        continue;
      }
      const s0 = this.buf[this.r];
      const nextIdx = (this.r + 1) % this.cap;
      const s1 = this.buf[nextIdx];
      let sample = s0 + (s1 - s0) * this.phase;
      if (this.fade > 0) {
        sample *= (65 - this.fade) / 64;
        this.fade--;
      }
      this.last = sample;
      out[i] = sample;

      this.phase += ratio;
      while (this.phase >= 1 && this.count > 0) {
        this.phase -= 1;
        this.r = (this.r + 1) % this.cap;
        this.count--;
      }
    }

    if (!underrunHere) {
      this.cleanFrames += out.length;
      if (this.cleanFrames >= sampleRate * 15 && this.prebuffer > this.basePrebuffer) {
        this.prebuffer = Math.max(this.basePrebuffer, this.prebuffer - 480);
        this.resumeTarget = Math.min(this.prebuffer, 2400);
        this.cleanFrames = 0;
      }
    }
    return true;
  }
}
registerProcessor('remote-audio-ring', RemoteAudioRingProcessor);
`;

export interface AudioPlayerOptions {
  onMediaPlay?: () => void;
  onMediaPause?: () => void;
}

export class AudioPlayer {
  private ctx: AudioContext | null = null;
  private workletNode: AudioWorkletNode | null = null;
  private scriptNode: ScriptProcessorNode | null = null;
  private keepAliveAudio: HTMLAudioElement | null = null;
  private silentWavUrl: string | null = null;
  private workletUrl: string | null = null;
  private enabled = false;
  private starting = false;
  private basePrebuffer = 4320; // 180ms LAN default
  private lipSyncMs = 0;
  private prebufferSamples = 4320;
  private resumeTarget = 2400;
  private hadUnderrun = false;
  private cleanFrames = 0;
  private pendingChunks: Array<{ samples: Float32Array; sampleRate: number }> = [];
  private onMediaPlay?: () => void;
  private onMediaPause?: () => void;
  private mediaSessionBound = false;

  // Fallback ScriptProcessor ring buffer state (for HTTP non-secure contexts)
  private ring = new Float32Array(RING_CAPACITY);
  private readIdx = 0;
  private writeIdx = 0;
  private count = 0;
  private inRate = 24000;
  private phase = 0;
  private lastSample = 0;
  private buffering = true;
  private fadeIn = 0;

  constructor(opts?: AudioPlayerOptions) {
    this.onMediaPlay = opts?.onMediaPlay;
    this.onMediaPause = opts?.onMediaPause;
  }

  private effectivePrebuffer(): number {
    return Math.min(
      9600,
      Math.max(2400, this.basePrebuffer + Math.round(this.lipSyncMs * 24))
    );
  }

  private syncPrebufferConfig(): void {
    const effective = this.effectivePrebuffer();
    this.prebufferSamples = Math.max(this.prebufferSamples, effective);
    this.resumeTarget = Math.min(this.prebufferSamples, 2400);
    this.workletNode?.port.postMessage({ type: 'config', prebuffer: effective });
  }

  public setWanMode(isWan: boolean): void {
    this.basePrebuffer = isWan ? 6720 : 4320; // 280ms WAN / 180ms LAN
    this.syncPrebufferConfig();
  }

  public setLipSyncOffsetMs(ms: number): void {
    this.lipSyncMs = Math.max(-100, Math.min(100, Math.round(Number.isFinite(ms) ? ms : 0)));
    const effective = this.effectivePrebuffer();
    this.prebufferSamples = effective;
    this.resumeTarget = Math.min(effective, 2400);
    this.workletNode?.port.postMessage({ type: 'config', prebuffer: effective });
  }

  private bindMediaSession(): void {
    if (this.mediaSessionBound || typeof navigator === 'undefined' || !('mediaSession' in navigator)) {
      return;
    }
    try {
      navigator.mediaSession.metadata = new MediaMetadata({
        title: 'REMOTE.LAPTOP AUDIO',
        artist: 'Live PC Audio',
        album: 'Remote Session',
      });
      navigator.mediaSession.setActionHandler('play', () => {
        this.onMediaPlay?.();
      });
      navigator.mediaSession.setActionHandler('pause', () => {
        this.onMediaPause?.();
      });
      navigator.mediaSession.setActionHandler('stop', () => {
        this.onMediaPause?.();
      });
      this.mediaSessionBound = true;
    } catch {}
  }

  private setMediaPlaybackState(state: 'playing' | 'paused' | 'none'): void {
    if (typeof navigator === 'undefined' || !('mediaSession' in navigator)) return;
    try {
      navigator.mediaSession.playbackState = state;
    } catch {}
  }

  private startBackgroundKeepAlive(): void {
    try {
      if (!this.silentWavUrl) {
        this.silentWavUrl = buildSilentWavUrl();
      }
      if (!this.keepAliveAudio) {
        const el = document.createElement('audio');
        el.loop = true;
        el.setAttribute('playsinline', 'true');
        el.volume = 0.01;
        el.src = this.silentWavUrl;
        el.style.display = 'none';
        document.body.appendChild(el);
        this.keepAliveAudio = el;
      }
      void this.keepAliveAudio.play().catch(() => {});
    } catch {}
    this.bindMediaSession();
    this.setMediaPlaybackState('playing');
  }

  public async start(): Promise<void> {
    this.enabled = true;
    if (!this.ctx) {
      const AudioCtx =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
      if (!AudioCtx) return;
      this.ctx = new AudioCtx({ latencyHint: 'interactive' });
    }
    if (this.ctx.state === 'suspended') {
      try {
        await this.ctx.resume();
      } catch {}
    }

    this.startBackgroundKeepAlive();

    if (this.workletNode || this.scriptNode || this.starting) {
      return;
    }

    this.starting = true;
    try {
      if (typeof this.ctx.audioWorklet !== 'undefined' && typeof AudioWorkletNode !== 'undefined') {
        try {
          if (!this.workletUrl) {
            const blob = new Blob([WORKLET_CODE], { type: 'application/javascript' });
            this.workletUrl = URL.createObjectURL(blob);
          }
          await this.ctx.audioWorklet.addModule(this.workletUrl);
          if (!this.ctx || !this.enabled) return;
          const node = new AudioWorkletNode(this.ctx, 'remote-audio-ring', {
            numberOfInputs: 0,
            numberOfOutputs: 1,
            outputChannelCount: [1],
          });
          node.port.postMessage({ type: 'config', prebuffer: this.effectivePrebuffer() });
          // Connect directly to native hardware output (bypasses glitchy WebRTC MediaStream FIFO on Android)
          node.connect(this.ctx.destination);
          this.workletNode = node;

          while (this.pendingChunks.length > 0) {
            const c = this.pendingChunks.shift()!;
            node.port.postMessage(
              { type: 'pcm', samples: c.samples, sampleRate: c.sampleRate },
              [c.samples.buffer]
            );
          }
          return;
        } catch {
          this.workletNode = null;
        }
      }
      this.attachScriptProcessor();
    } finally {
      this.starting = false;
    }
  }

  private attachScriptProcessor(): void {
    if (!this.ctx) return;
    // 4096 samples (~85ms @ 48kHz) ensures even low-spec phones painting video never drop an audio callback
    const node = this.ctx.createScriptProcessor(4096, 0, 1);
    node.onaudioprocess = (ev) => {
      const out = ev.outputBuffer.getChannelData(0);
      if (!this.enabled || !this.ctx) {
        out.fill(0);
        return;
      }
      if (this.buffering) {
        const target = this.hadUnderrun ? this.resumeTarget : this.prebufferSamples;
        if (this.count >= target) {
          this.buffering = false;
          this.fadeIn = 64;
        } else {
          for (let i = 0; i < out.length; i++) {
            this.lastSample *= 0.92;
            out[i] = this.lastSample;
          }
          return;
        }
      }

      const baseRatio = this.inRate / this.ctx.sampleRate;
      const lowWater = this.prebufferSamples * 0.45;
      const highWater = this.prebufferSamples + 4800;
      const ratio =
        this.count > highWater
          ? baseRatio * 1.03
          : this.count < lowWater
            ? baseRatio * 0.96
            : baseRatio;

      let underrunHere = false;
      for (let i = 0; i < out.length; i++) {
        if (this.count <= 1) {
          this.buffering = true;
          this.hadUnderrun = true;
          underrunHere = true;
          this.prebufferSamples = Math.min(9600, this.prebufferSamples + 960);
          this.resumeTarget = Math.min(this.prebufferSamples, 2400);
          this.cleanFrames = 0;
          this.lastSample *= 0.92;
          out[i] = this.lastSample;
          continue;
        }
        const s0 = this.ring[this.readIdx];
        const nextIdx = (this.readIdx + 1) % RING_CAPACITY;
        const s1 = this.ring[nextIdx];
        let sample = s0 + (s1 - s0) * this.phase;
        if (this.fadeIn > 0) {
          sample *= (65 - this.fadeIn) / 64;
          this.fadeIn--;
        }
        this.lastSample = sample;
        out[i] = sample;

        this.phase += ratio;
        while (this.phase >= 1 && this.count > 0) {
          this.phase -= 1;
          this.readIdx = (this.readIdx + 1) % RING_CAPACITY;
          this.count--;
        }
      }

      if (!underrunHere) {
        this.cleanFrames += out.length;
        if (this.cleanFrames >= this.ctx.sampleRate * 15 && this.prebufferSamples > this.basePrebuffer) {
          this.prebufferSamples = Math.max(this.basePrebuffer, this.prebufferSamples - 480);
          this.resumeTarget = Math.min(this.prebufferSamples, 2400);
          this.cleanFrames = 0;
        }
      }
    };
    node.connect(this.ctx.destination);
    this.scriptNode = node;
    while (this.pendingChunks.length > 0) {
      const c = this.pendingChunks.shift()!;
      this.enqueueScriptFloat32(c.samples, c.sampleRate);
    }
  }

  private enqueueScriptFloat32(samples: Float32Array, sampleRate: number): void {
    this.inRate = sampleRate || 24000;
    for (let i = 0; i < samples.length; i++) {
      this.ring[this.writeIdx] = samples[i];
      this.writeIdx = (this.writeIdx + 1) % RING_CAPACITY;
      if (this.count < RING_CAPACITY) {
        this.count++;
      } else {
        this.readIdx = (this.readIdx + 1) % RING_CAPACITY;
      }
    }
    if (this.count > MAX_WATER) {
      const drop = this.count - this.prebufferSamples;
      if (drop > 0) {
        this.readIdx = (this.readIdx + drop) % RING_CAPACITY;
        this.count = this.prebufferSamples;
        this.phase = 0;
      }
    }
  }

  public resetBuffer(): void {
    this.readIdx = 0;
    this.writeIdx = 0;
    this.count = 0;
    this.phase = 0;
    this.lastSample = 0;
    this.buffering = true;
    this.hadUnderrun = false;
    this.cleanFrames = 0;
    const effective = this.effectivePrebuffer();
    this.prebufferSamples = effective;
    this.resumeTarget = Math.min(effective, 2400);
    this.fadeIn = 0;
    this.pendingChunks = [];
    this.workletNode?.port.postMessage({ type: 'config', prebuffer: effective });
    this.workletNode?.port.postMessage({ type: 'reset' });
  }

  public stop(): void {
    this.enabled = false;
    this.resetBuffer();
    this.setMediaPlaybackState('paused');
    try {
      this.keepAliveAudio?.pause();
    } catch {}
    if (this.ctx && this.ctx.state === 'running') {
      void this.ctx.suspend().catch(() => {});
    }
  }

  public destroy(): void {
    this.enabled = false;
    this.pendingChunks = [];
    this.setMediaPlaybackState('none');
    try {
      this.workletNode?.disconnect();
    } catch {}
    this.workletNode = null;
    try {
      this.scriptNode?.disconnect();
    } catch {}
    this.scriptNode = null;
    if (this.keepAliveAudio) {
      try {
        this.keepAliveAudio.pause();
        this.keepAliveAudio.src = '';
        this.keepAliveAudio.remove();
      } catch {}
      this.keepAliveAudio = null;
    }
    if (this.silentWavUrl) {
      URL.revokeObjectURL(this.silentWavUrl);
      this.silentWavUrl = null;
    }
    if (this.workletUrl) {
      URL.revokeObjectURL(this.workletUrl);
      this.workletUrl = null;
    }
    if (this.ctx) {
      void this.ctx.close().catch(() => {});
      this.ctx = null;
    }
  }

  public pushPcm(pcm: Int16Array, sampleRate: number): void {
    if (!this.enabled || !this.ctx || pcm.length === 0) return;
    if (this.ctx.state === 'suspended') {
      void this.ctx.resume().catch(() => {});
      return;
    }

    const f32 = new Float32Array(pcm.length);
    for (let i = 0; i < pcm.length; i++) {
      f32[i] = pcm[i] / 32768;
    }

    if (this.workletNode) {
      this.workletNode.port.postMessage(
        { type: 'pcm', samples: f32, sampleRate },
        [f32.buffer]
      );
      return;
    }

    if (this.scriptNode) {
      this.enqueueScriptFloat32(f32, sampleRate);
      return;
    }

    if (this.pendingChunks.length < 32) {
      this.pendingChunks.push({ samples: f32, sampleRate });
    }
  }
}
