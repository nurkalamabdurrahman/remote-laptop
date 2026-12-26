function splitAnnexBNals(data: Uint8Array): Uint8Array[] {
  const nals: Uint8Array[] = [];
  let start = -1;
  let i = 0;
  while (i + 3 <= data.length) {
    let scLen = 0;
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1) {
      scLen = 3;
    } else if (
      i + 4 <= data.length &&
      data[i] === 0 &&
      data[i + 1] === 0 &&
      data[i + 2] === 0 &&
      data[i + 3] === 1
    ) {
      scLen = 4;
    }
    if (scLen > 0) {
      if (start >= 0 && i > start) {
        nals.push(data.subarray(start, i));
      }
      i += scLen;
      start = i;
    } else {
      i++;
    }
  }
  if (start >= 0 && start < data.length) {
    nals.push(data.subarray(start));
  }
  return nals;
}

export class H264StreamDecoder {
  private videoEl: HTMLVideoElement;
  private canvas: HTMLCanvasElement;
  private ctx: CanvasRenderingContext2D | null;
  private onFrameRendered?: (w: number, h: number) => void;
  private onFallbackToJpeg?: () => void;
  private onRequestKeyframe?: () => void;
  private lastKeyframeReqAt = 0;

  private supported = false;
  private destroyed = false;
  private sps: Uint8Array | null = null;
  private curW = 0;
  private curH = 0;
  private desktopW = 0;
  private desktopH = 0;

  private wcDecoder: VideoDecoder | null = null;
  private wcConfigured = false;
  private wcConfigKey = '';
  private wcNeedKeyframe = true;

  constructor(opts: {
    videoEl: HTMLVideoElement;
    canvas: HTMLCanvasElement;
    onFrameRendered?: (w: number, h: number) => void;
    onFallbackToJpeg?: () => void;
    onRequestKeyframe?: () => void;
  }) {
    this.videoEl = opts.videoEl;
    this.canvas = opts.canvas;
    this.ctx =
      this.canvas.getContext('2d', { alpha: false, desynchronized: true } as CanvasRenderingContext2DSettings) ||
      this.canvas.getContext('2d', { alpha: false });
    this.onFrameRendered = opts.onFrameRendered;
    this.onFallbackToJpeg = opts.onFallbackToJpeg;
    this.onRequestKeyframe = opts.onRequestKeyframe;
    this.supported = H264StreamDecoder.isSupported();
  }

  public static isSupported(): boolean {
    return (
      typeof window !== 'undefined' &&
      window.isSecureContext &&
      typeof VideoDecoder === 'function' &&
      typeof EncodedVideoChunk === 'function'
    );
  }

  public pushFrame(
    annexB: Uint8Array,
    isIdr: boolean,
    tsMs: number,
    width: number,
    height: number,
    desktopW = width,
    desktopH = height
  ): void {
    if (this.destroyed || !this.supported) return;
    this.desktopW = desktopW;
    this.desktopH = desktopH;

    const nals = splitAnnexBNals(annexB);
    if (nals.length === 0) return;

    let gotNewParamSets = false;
    for (const nal of nals) {
      const nt = nal[0] & 0x1f;
      if (nt === 7) {
        this.sps = nal.slice();
        gotNewParamSets = true;
      }
    }

    if (width !== this.curW || height !== this.curH) {
      this.curW = width;
      this.curH = height;
      this.wcConfigured = false;
    }

    this.pushWebCodecs(annexB, isIdr, tsMs, width, height, gotNewParamSets);
  }

  private pushWebCodecs(
    annexB: Uint8Array,
    isIdr: boolean,
    tsMs: number,
    width: number,
    height: number,
    gotNewParamSets: boolean
  ): void {
    if (!this.wcDecoder || this.wcDecoder.state === 'closed') {
      this.wcConfigured = false;
      this.wcConfigKey = '';
      this.wcNeedKeyframe = true;
      this.wcDecoder = new VideoDecoder({
        output: (frame) => {
          if (!this.destroyed && this.ctx) {
            if (this.canvas.width !== frame.displayWidth || this.canvas.height !== frame.displayHeight) {
              this.canvas.width = frame.displayWidth;
              this.canvas.height = frame.displayHeight;
            }
            this.ctx.drawImage(frame, 0, 0);
            this.onFrameRendered?.(
              this.desktopW || frame.displayWidth,
              this.desktopH || frame.displayHeight
            );
          }
          frame.close();
        },
        error: () => {
          this.fallback();
        },
      });
    }

    const profileHex =
      this.sps && this.sps.length >= 4
        ? `${this.sps[1].toString(16).padStart(2, '0')}${this.sps[2].toString(16).padStart(2, '0')}${this.sps[3].toString(16).padStart(2, '0')}`
        : '42E01F';
    const nextConfigKey = `${profileHex}:${width}x${height}`;

    if (!this.wcConfigured || (gotNewParamSets && nextConfigKey !== this.wcConfigKey)) {
      if (!isIdr && !this.wcConfigured) return;
      this.wcDecoder.configure({
        codec: `avc1.${profileHex}`,
        codedWidth: width,
        codedHeight: height,
        hardwareAcceleration: 'prefer-hardware',
        optimizeForLatency: true,
      });
      this.wcConfigured = true;
      this.wcConfigKey = nextConfigKey;
      this.wcNeedKeyframe = false;
    }

    if (this.wcNeedKeyframe && !isIdr) {
      const now = performance.now();
      if (now - this.lastKeyframeReqAt > 400) {
        this.lastKeyframeReqAt = now;
        this.onRequestKeyframe?.();
      }
      return;
    }
    if (this.wcDecoder.decodeQueueSize > 4 && !isIdr) {
      this.wcNeedKeyframe = true;
      const now = performance.now();
      if (now - this.lastKeyframeReqAt > 400) {
        this.lastKeyframeReqAt = now;
        this.onRequestKeyframe?.();
      }
      return;
    }
    if (isIdr) this.wcNeedKeyframe = false;

    const chunk = new EncodedVideoChunk({
      type: isIdr ? 'key' : 'delta',
      timestamp: tsMs * 1000,
      data: annexB,
    });
    this.wcDecoder.decode(chunk);
  }

  private fallback(): void {
    if (this.destroyed) return;
    this.supported = false;
    this.videoEl.style.display = 'none';
    this.canvas.style.display = 'block';
    this.onFallbackToJpeg?.();
  }

  public destroy(): void {
    this.destroyed = true;
    try {
      if (this.wcDecoder && this.wcDecoder.state !== 'closed') {
        this.wcDecoder.close();
      }
    } catch {}
    this.wcDecoder = null;
    this.videoEl.style.display = 'none';
    this.canvas.style.display = 'block';
  }
}
