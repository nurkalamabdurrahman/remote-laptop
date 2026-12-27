import { clampPan, mapClientToDesktop } from './inputMath';
import type { BatchPatchItem } from './protocol';

type FrameJob =
  | { kind: 'full'; jpeg: Uint8Array; fullW: number; fullH: number; onDecoded?: () => void }
  | {
    kind: 'patch';
    jpeg: Uint8Array;
    x: number;
    y: number;
    w: number;
    h: number;
    fullW: number;
    fullH: number;
    onDecoded?: () => void;
  }
  | {
    kind: 'batch';
    patches: BatchPatchItem[];
    fullW: number;
    fullH: number;
    onDecoded?: () => void;
  };

export class ScreenRenderer {
  private canvas: HTMLCanvasElement;
  private videoEl: HTMLVideoElement | null = null;
  private glCanvas: HTMLCanvasElement | null = null;
  private cursorCanvas: HTMLCanvasElement | null = null;
  private ctx: CanvasRenderingContext2D | null;
  private cursorEl: HTMLElement | null;
  private decoding = false;
  private frameQueue: FrameJob[] = [];
  private zoom = 1;
  private panX = 0;
  private panY = 0;
  private fpsCounter = 0;
  private currentFps = 0;
  private onStats?: (fps: number, width: number, height: number) => void;
  private onZoomChange?: (zoom: number) => void;
  private frameWidth = 0;
  private frameHeight = 0;
  private cursorX = -1;
  private cursorY = -1;
  private cursorRenderX = -1;
  private cursorRenderY = -1;
  private cursorHotX = 0;
  private cursorHotY = 0;
  private cursorW = 0;
  private cursorH = 0;
  private hasCursorSprite = false;
  private cursorHidden = false;
  private lastCursorKey = '';
  private lastSpriteSizeKey = '';
  private maxBackingWidth = 1024;
  private statsTimer: number | null = null;
  private rtcActive = false;
  private glActive = false;
  private cursorRafPending = false;
  private lastCursorRafAt = 0;
  private transformRafId: number | null = null;
  private cachedCanvasBoxW = 0;
  private cachedCanvasBoxH = 0;
  private cachedVideoBoxW = 0;
  private cachedVideoBoxH = 0;
  private cachedGlBoxW = 0;
  private cachedGlBoxH = 0;
  private cachedContainerRect: { left: number; top: number; width: number; height: number } | null = null;
  private invalidateContainerRect = (): void => {
    this.cachedContainerRect = null;
  };
  private resizeObserver: ResizeObserver | null = null;
  private destroyed = false;

  constructor(
    canvas: HTMLCanvasElement,
    cursorEl: HTMLElement | null,
    onStats?: (fps: number, width: number, height: number) => void,
    onZoomChange?: (zoom: number) => void
  ) {
    this.canvas = canvas;
    this.cursorEl = cursorEl;
    this.ctx =
      canvas.getContext('2d', { alpha: false, desynchronized: true } as CanvasRenderingContext2DSettings) ||
      canvas.getContext('2d', { alpha: false });
    this.onStats = onStats;
    this.onZoomChange = onZoomChange;

    this.statsTimer = window.setInterval(() => {
      this.currentFps = this.fpsCounter;
      this.fpsCounter = 0;
      this.onStats?.(this.currentFps, this.frameWidth, this.frameHeight);
    }, 1000);

    if (typeof ResizeObserver !== 'undefined') {
      this.resizeObserver = new ResizeObserver((entries) => {
        this.cachedContainerRect = null;
        for (const entry of entries) {
          const w = entry.contentRect.width;
          const h = entry.contentRect.height;
          if (entry.target === this.canvas) {
            this.cachedCanvasBoxW = w;
            this.cachedCanvasBoxH = h;
          } else if (entry.target === this.videoEl) {
            this.cachedVideoBoxW = w;
            this.cachedVideoBoxH = h;
          } else if (entry.target === this.glCanvas) {
            this.cachedGlBoxW = w;
            this.cachedGlBoxH = h;
          }
        }
        if (this.zoom > 1) {
          const boxW =
            this.canvas.parentElement?.clientWidth ||
            this.cachedVideoBoxW ||
            this.cachedCanvasBoxW ||
            0;
          const boxH =
            this.canvas.parentElement?.clientHeight ||
            this.cachedVideoBoxH ||
            this.cachedCanvasBoxH ||
            0;
          const clamped = clampPan(this.zoom, this.panX, this.panY, boxW, boxH);
          if (clamped.panX !== this.panX || clamped.panY !== this.panY) {
            this.panX = clamped.panX;
            this.panY = clamped.panY;
            const transform = `translate3d(${this.panX.toFixed(1)}px, ${this.panY.toFixed(1)}px, 0) scale(${this.zoom.toFixed(4)})`;
            this.canvas.style.transform = transform;
            if (this.videoEl) this.videoEl.style.transform = transform;
            if (this.glCanvas) this.glCanvas.style.transform = transform;
          }
        }
        this.positionCursorOverlay();
      });
      this.resizeObserver.observe(this.canvas);
    }
    window.addEventListener('resize', this.invalidateContainerRect, { passive: true });
    window.addEventListener('scroll', this.invalidateContainerRect, { passive: true });
  }

  public destroy(): void {
    this.destroyed = true;
    window.removeEventListener('resize', this.invalidateContainerRect);
    window.removeEventListener('scroll', this.invalidateContainerRect);
    if (this.transformRafId !== null) {
      cancelAnimationFrame(this.transformRafId);
      this.transformRafId = null;
    }
    if (this.statsTimer !== null) {
      clearInterval(this.statsTimer);
      this.statsTimer = null;
    }
    this.resizeObserver?.disconnect();
    this.resizeObserver = null;
    this.frameQueue = [];
    if (this.cursorEl) this.cursorEl.style.display = 'none';
  }

  public setRtcActive(active: boolean): void {
    this.rtcActive = active;
    if (active) {
      if (this.statsTimer !== null) {
        clearInterval(this.statsTimer);
        this.statsTimer = null;
      }
      if (this.canvas.width !== 1 || this.canvas.height !== 1) {
        this.canvas.width = 1;
        this.canvas.height = 1;
      }
    } else if (this.statsTimer === null && !this.destroyed) {
      this.statsTimer = window.setInterval(() => {
        this.currentFps = this.fpsCounter;
        this.fpsCounter = 0;
        this.onStats?.(this.currentFps, this.frameWidth, this.frameHeight);
      }, 1000);
    }
  }

  public isRtcActive(): boolean {
    return this.rtcActive;
  }

  public isBusy(): boolean {
    return this.decoding || this.frameQueue.length > 0;
  }

  public hasBacklog(): boolean {
    return this.frameQueue.length > 0;
  }

  public setMaxBackingWidth(maxW: number): void {
    this.maxBackingWidth = Math.max(480, Math.min(2560, Math.round(maxW)));
  }

  public setVideoElement(el: HTMLVideoElement | null): void {
    this.videoEl = el;
    if (el && this.resizeObserver) {
      this.resizeObserver.observe(el);
    }
  }

  public setOverlayElements(
    glCanvas: HTMLCanvasElement | null,
    cursorCanvas: HTMLCanvasElement | null
  ): void {
    this.glCanvas = glCanvas;
    this.cursorCanvas = cursorCanvas;
    if (glCanvas && this.resizeObserver) {
      this.resizeObserver.observe(glCanvas);
    }
  }

  public setGlActive(active: boolean): void {
    this.glActive = active;
    this.positionCursorOverlay();
  }

  public setCursorShape(
    w: number,
    h: number,
    hotX: number,
    hotY: number,
    rgba: Uint8Array
  ): void {
    if (this.destroyed || !this.cursorEl || !this.cursorCanvas) return;
    if (w <= 0 || h <= 0 || rgba.byteLength < w * h * 4) return;
    const c = this.cursorCanvas;
    if (c.width !== w || c.height !== h) {
      c.width = w;
      c.height = h;
    }
    const cctx = c.getContext('2d');
    if (!cctx) return;
    const imgData = new ImageData(new Uint8ClampedArray(rgba.subarray(0, w * h * 4)), w, h);
    cctx.clearRect(0, 0, w, h);
    cctx.putImageData(imgData, 0, 0);
    this.cursorW = w;
    this.cursorH = h;
    this.cursorHotX = hotX;
    this.cursorHotY = hotY;
    this.hasCursorSprite = true;
    this.lastCursorKey = '';
    this.lastSpriteSizeKey = '';
    this.cursorEl.classList.add('has-sprite');
    this.positionCursorOverlay();
  }

  public setDesktopDims(w: number, h: number): void {
    if (w > 0 && h > 0 && (w !== this.frameWidth || h !== this.frameHeight)) {
      this.frameWidth = w;
      this.frameHeight = h;
      this.positionCursorOverlay();
    }
  }

  public recordExternalFrame(width: number, height: number): void {
    if (this.destroyed) return;
    const dimsChanged = width !== this.frameWidth || height !== this.frameHeight;
    this.frameWidth = width;
    this.frameHeight = height;
    this.fpsCounter++;
    if (dimsChanged) {
      this.positionCursorOverlay();
    }
  }

  public getDesktopDims(): { width: number; height: number } {
    return { width: this.frameWidth, height: this.frameHeight };
  }

  public clientToDesktopCoords(clientX: number, clientY: number): { x: number; y: number } | null {
    const container = this.canvas.parentElement;
    if (!container || this.frameWidth <= 0 || this.frameHeight <= 0) return null;
    const usingGl =
      this.glActive && this.glCanvas !== null && this.glCanvas.style.display !== 'none';
    const usingVideo =
      !usingGl &&
      this.videoEl !== null &&
      this.videoEl.style.display !== 'none' &&
      (this.videoEl.videoWidth > 0 || this.frameWidth > 0);
    const activeEl = usingGl ? this.glCanvas! : usingVideo ? this.videoEl! : this.canvas;
    const vidW =
      activeEl instanceof HTMLVideoElement
        ? activeEl.videoWidth || this.frameWidth
        : usingGl
          ? this.videoEl?.videoWidth || this.frameWidth
          : activeEl.width;
    const vidH =
      activeEl instanceof HTMLVideoElement
        ? activeEl.videoHeight || this.frameHeight
        : usingGl
          ? this.videoEl?.videoHeight || this.frameHeight
          : activeEl.height;
    if (vidW <= 0 || vidH <= 0) return null;

    let rect = this.cachedContainerRect;
    if (!rect) {
      const raw = container.getBoundingClientRect();
      rect = { left: raw.left, top: raw.top, width: raw.width, height: raw.height };
      this.cachedContainerRect = rect;
    }
    const boxW = rect.width;
    const boxH = rect.height;
    if (boxW <= 0 || boxH <= 0) return null;

    const localX = clientX - rect.left;
    const localY = clientY - rect.top;
    return mapClientToDesktop(
      localX,
      localY,
      boxW,
      boxH,
      vidW,
      vidH,
      this.frameWidth,
      this.frameHeight,
      this.zoom,
      this.panX,
      this.panY
    );
  }

  public getZoom(): number {
    return this.zoom;
  }

  public getPan(): { x: number; y: number } {
    return { x: this.panX, y: this.panY };
  }

  public setTransform(zoom: number, panX = this.panX, panY = this.panY): void {
    this.zoom = Math.max(1, Math.min(3.5, zoom));
    if (this.zoom === 1) {
      this.panX = 0;
      this.panY = 0;
    } else {
      const boxW =
        this.canvas.parentElement?.clientWidth ||
        this.cachedVideoBoxW ||
        this.cachedCanvasBoxW ||
        0;
      const boxH =
        this.canvas.parentElement?.clientHeight ||
        this.cachedVideoBoxH ||
        this.cachedCanvasBoxH ||
        0;
      const clamped = clampPan(this.zoom, panX, panY, boxW, boxH);
      this.panX = clamped.panX;
      this.panY = clamped.panY;
    }
    if (this.transformRafId === null && !this.destroyed) {
      this.transformRafId = requestAnimationFrame(() => {
        this.transformRafId = null;
        if (this.destroyed) return;
        const transform = `translate3d(${this.panX.toFixed(1)}px, ${this.panY.toFixed(1)}px, 0) scale(${this.zoom.toFixed(4)})`;
        this.canvas.style.transform = transform;
        if (this.videoEl) {
          this.videoEl.style.transform = transform;
        }
        if (this.glCanvas) {
          this.glCanvas.style.transform = transform;
        }
        this.positionCursorOverlay();
      });
    }
    this.onZoomChange?.(this.zoom);
    this.scheduleCursorOverlay();
  }

  public setCursorHidden(hidden: boolean): void {
    this.cursorHidden = hidden;
    if (hidden && this.cursorEl) {
      this.cursorEl.style.display = 'none';
      this.lastCursorKey = 'none';
    } else {
      this.positionCursorOverlay();
    }
  }

  public updateCursor(x: number, y: number): void {
    this.cursorX = x;
    this.cursorY = y;
    if (this.cursorRenderX < 0 || this.cursorRenderY < 0) {
      this.cursorRenderX = x;
      this.cursorRenderY = y;
    }
    this.scheduleCursorOverlay();
  }

  public nudgeCursorLocal(dx: number, dy: number): void {
    if (this.frameWidth <= 0 || this.frameHeight <= 0) return;
    if (this.cursorX < 0 || this.cursorY < 0) return;
    this.cursorX = Math.max(0, Math.min(this.frameWidth - 1, this.cursorX + dx));
    this.cursorY = Math.max(0, Math.min(this.frameHeight - 1, this.cursorY + dy));
    this.scheduleCursorOverlay();
  }

  private scheduleCursorOverlay(): void {
    if (!this.cursorEl || this.cursorRafPending || this.destroyed) return;
    this.cursorRafPending = true;
    requestAnimationFrame((ts) => {
      this.cursorRafPending = false;
      if (this.destroyed || this.cursorX < 0 || this.cursorY < 0) {
        this.lastCursorRafAt = 0;
        this.positionCursorOverlay();
        return;
      }
      if (this.cursorRenderX < 0 || this.cursorRenderY < 0) {
        this.cursorRenderX = this.cursorX;
        this.cursorRenderY = this.cursorY;
        this.lastCursorRafAt = 0;
      } else {
        const dx = this.cursorX - this.cursorRenderX;
        const dy = this.cursorY - this.cursorRenderY;
        if (Math.abs(dx) < 0.4 && Math.abs(dy) < 0.4) {
          this.cursorRenderX = this.cursorX;
          this.cursorRenderY = this.cursorY;
          this.lastCursorRafAt = 0;
        } else {
          const dtMs =
            this.lastCursorRafAt > 0
              ? Math.min(50, Math.max(4, ts - this.lastCursorRafAt))
              : 16.67;
          this.lastCursorRafAt = ts;
          const alpha = 1 - Math.exp(-dtMs / 14);
          this.cursorRenderX += dx * alpha;
          this.cursorRenderY += dy * alpha;
          this.scheduleCursorOverlay();
        }
      }
      this.positionCursorOverlay();
    });
  }

  public pushFrame(
    jpegBytes: Uint8Array,
    width: number,
    height: number,
    onDecoded?: () => void
  ): void {
    if (this.destroyed) return;
    this.frameWidth = width;
    this.frameHeight = height;
    // A full frame supersedes any older queued frames/patches; fire skipped callbacks so ACKs don't leak
    while (this.frameQueue.length > 0) {
      const dropped = this.frameQueue.shift();
      dropped?.onDecoded?.();
    }
    this.frameQueue.push({ kind: 'full', jpeg: jpegBytes, fullW: width, fullH: height, onDecoded });
    if (!this.decoding) {
      void this.flushNextFrame();
    }
  }

  public pushPatch(
    jpegBytes: Uint8Array,
    x: number,
    y: number,
    w: number,
    h: number,
    fullW: number,
    fullH: number,
    onDecoded?: () => void
  ): void {
    if (this.destroyed) return;
    this.frameWidth = fullW;
    this.frameHeight = fullH;
    if (this.frameQueue.length >= 2) {
      const dropped = this.frameQueue.shift();
      dropped?.onDecoded?.();
    }
    this.frameQueue.push({ kind: 'patch', jpeg: jpegBytes, x, y, w, h, fullW, fullH, onDecoded });
    if (!this.decoding) {
      void this.flushNextFrame();
    }
  }

  public pushPatchBatch(
    fullW: number,
    fullH: number,
    patches: BatchPatchItem[],
    onDecoded?: () => void
  ): void {
    if (this.destroyed || patches.length === 0) {
      onDecoded?.();
      return;
    }
    this.frameWidth = fullW;
    this.frameHeight = fullH;
    let coveredArea = 0;
    for (const p of patches) {
      coveredArea += p.w * p.h;
    }
    if (coveredArea >= fullW * fullH * 0.88) {
      while (this.frameQueue.length > 0) {
        const dropped = this.frameQueue.shift();
        dropped?.onDecoded?.();
      }
    } else if (this.frameQueue.length >= 2) {
      const dropped = this.frameQueue.shift();
      dropped?.onDecoded?.();
    }
    this.frameQueue.push({ kind: 'batch', fullW, fullH, patches, onDecoded });
    if (!this.decoding) {
      void this.flushNextFrame();
    }
  }

  private computeBackingSize(fullW: number, fullH: number): [number, number] {
    if (fullW <= 0 || fullH <= 0) return [0, 0];
    const maxW = this.maxBackingWidth;
    if (fullW <= maxW) return [fullW, fullH];
    const scale = maxW / fullW;
    const bw = Math.max(16, Math.round(fullW * scale) & ~1);
    const bh = Math.max(16, Math.round(fullH * scale) & ~1);
    return [bw, bh];
  }

  private ensureCanvasSize(fullW: number, fullH: number): void {
    const [bw, bh] = this.computeBackingSize(fullW, fullH);
    if (bw <= 0 || bh <= 0) return;
    if (this.canvas.width !== bw || this.canvas.height !== bh) {
      this.canvas.width = bw;
      this.canvas.height = bh;
    }
  }

  private decodeBlob(jpeg: Uint8Array): Promise<ImageBitmap | HTMLImageElement> {
    const view = new Uint8Array(
      jpeg.buffer as ArrayBuffer,
      jpeg.byteOffset,
      jpeg.byteLength
    );
    const blob = new Blob([view], { type: 'image/jpeg' });
    if (typeof createImageBitmap === 'function') {
      return createImageBitmap(blob, {
        premultiplyAlpha: 'none',
        colorSpaceConversion: 'none',
      });
    }
    return new Promise((resolve, reject) => {
      const url = URL.createObjectURL(blob);
      const img = new Image();
      img.onload = () => {
        URL.revokeObjectURL(url);
        resolve(img);
      };
      img.onerror = (err) => {
        URL.revokeObjectURL(url);
        reject(err);
      };
      img.src = url;
    });
  }

  private releaseSource(src: ImageBitmap | HTMLImageElement): void {
    if (typeof ImageBitmap !== 'undefined' && src instanceof ImageBitmap) {
      src.close();
    }
  }

  private async flushNextFrame(): Promise<void> {
    if (this.destroyed || this.frameQueue.length === 0) return;
    this.decoding = true;
    const job = this.frameQueue.shift()!;

    try {
      if (job.kind === 'batch') {
        const sources = await Promise.all(job.patches.map((p) => this.decodeBlob(p.jpeg)));
        if (this.destroyed) {
          for (const s of sources) this.releaseSource(s);
          this.decoding = false;
          return;
        }
        if (this.ctx) {
          this.ensureCanvasSize(job.fullW, job.fullH);
          const cw = this.canvas.width;
          const ch = this.canvas.height;
          const fw = Math.max(1, job.fullW);
          const fh = Math.max(1, job.fullH);
          for (let i = 0; i < job.patches.length; i++) {
            const p = job.patches[i];
            const dx = Math.round((p.x / fw) * cw);
            const dy = Math.round((p.y / fh) * ch);
            const dx2 = Math.round(((p.x + p.w) / fw) * cw);
            const dy2 = Math.round(((p.y + p.h) / fh) * ch);
            const dw = Math.max(1, dx2 - dx);
            const dh = Math.max(1, dy2 - dy);
            this.ctx.drawImage(sources[i], dx, dy, dw, dh);
          }
          this.positionCursorOverlay();
        }
        for (const s of sources) this.releaseSource(s);
      } else {
        const src = await this.decodeBlob(job.jpeg);
        if (this.destroyed) {
          this.releaseSource(src);
          this.decoding = false;
          return;
        }
        const srcW =
          typeof ImageBitmap !== 'undefined' && src instanceof ImageBitmap
            ? src.width
            : (src as HTMLImageElement).naturalWidth || job.fullW;
        const srcH =
          typeof ImageBitmap !== 'undefined' && src instanceof ImageBitmap
            ? src.height
            : (src as HTMLImageElement).naturalHeight || job.fullH;
        this.commitJobWithSource(job, src, srcW, srcH);
        this.releaseSource(src);
      }
      this.fpsCounter++;
      job.onDecoded?.();
      this.decoding = false;
      if (this.frameQueue.length > 0 && !this.destroyed) void this.flushNextFrame();
    } catch {
      job.onDecoded?.();
      this.decoding = false;
      if (this.frameQueue.length > 0 && !this.destroyed) void this.flushNextFrame();
    }
  }

  private commitJobWithSource(
    job: Exclude<FrameJob, { kind: 'batch' }>,
    src: CanvasImageSource,
    _srcW: number,
    _srcH: number
  ): void {
    if (!this.ctx || this.destroyed) return;
    if (job.kind === 'full') {
      this.ensureCanvasSize(job.fullW, job.fullH);
      this.ctx.drawImage(src, 0, 0, this.canvas.width, this.canvas.height);
    } else {
      this.ensureCanvasSize(job.fullW, job.fullH);
      const cw = this.canvas.width;
      const ch = this.canvas.height;
      const fw = Math.max(1, job.fullW);
      const fh = Math.max(1, job.fullH);
      const dx = Math.round((job.x / fw) * cw);
      const dy = Math.round((job.y / fh) * ch);
      const dx2 = Math.round(((job.x + job.w) / fw) * cw);
      const dy2 = Math.round(((job.y + job.h) / fh) * ch);
      this.ctx.drawImage(src, dx, dy, Math.max(1, dx2 - dx), Math.max(1, dy2 - dy));
    }
    this.positionCursorOverlay();
  }

  private positionCursorOverlay(): void {
    if (!this.cursorEl || this.destroyed) return;
    if (this.cursorHidden) {
      this.cursorEl.style.display = 'none';
      this.lastCursorKey = 'none';
      return;
    }
    const usingGl =
      this.glActive &&
      this.glCanvas !== null &&
      this.glCanvas.style.display !== 'none' &&
      ((this.cachedGlBoxW > 0 && this.cachedGlBoxH > 0) ||
        (this.glCanvas.clientWidth > 0 && this.glCanvas.clientHeight > 0));
    const usingVideo =
      !usingGl &&
      this.videoEl !== null &&
      this.videoEl.style.display !== 'none' &&
      ((this.cachedVideoBoxW > 0 && this.cachedVideoBoxH > 0) ||
        (this.videoEl.clientWidth > 0 && this.videoEl.clientHeight > 0));
    const activeEl = usingGl ? this.glCanvas! : usingVideo ? this.videoEl! : this.canvas;
    const vidW =
      activeEl instanceof HTMLVideoElement
        ? activeEl.videoWidth || this.frameWidth
        : usingGl
          ? this.videoEl?.videoWidth || this.frameWidth
          : activeEl.width;
    const vidH =
      activeEl instanceof HTMLVideoElement
        ? activeEl.videoHeight || this.frameHeight
        : usingGl
          ? this.videoEl?.videoHeight || this.frameHeight
          : activeEl.height;
    if (
      this.cursorX < 0 ||
      this.cursorY < 0 ||
      this.frameWidth <= 0 ||
      this.frameHeight <= 0 ||
      vidW <= 0 ||
      vidH <= 0
    ) {
      this.cursorEl.style.display = 'none';
      this.lastCursorKey = 'none';
      return;
    }

    let boxW = usingGl
      ? this.cachedGlBoxW
      : usingVideo
        ? this.cachedVideoBoxW
        : this.cachedCanvasBoxW;
    let boxH = usingGl
      ? this.cachedGlBoxH
      : usingVideo
        ? this.cachedVideoBoxH
        : this.cachedCanvasBoxH;
    if (boxW <= 0 || boxH <= 0) {
      boxW = activeEl.clientWidth;
      boxH = activeEl.clientHeight;
      if (usingGl) {
        this.cachedGlBoxW = boxW;
        this.cachedGlBoxH = boxH;
      } else if (usingVideo) {
        this.cachedVideoBoxW = boxW;
        this.cachedVideoBoxH = boxH;
      } else {
        this.cachedCanvasBoxW = boxW;
        this.cachedCanvasBoxH = boxH;
      }
    }
    if (boxW <= 0 || boxH <= 0) return;

    const vidAspect = vidW / vidH;
    const boxAspect = boxW / boxH;
    let drawW = boxW;
    let drawH = boxH;
    if (vidAspect > boxAspect) {
      drawH = boxW / vidAspect;
    } else {
      drawW = boxH * vidAspect;
    }
    const baseLeft = (boxW - drawW) / 2;
    const baseTop = (boxH - drawH) / 2;
    const rx = this.cursorRenderX >= 0 ? this.cursorRenderX : this.cursorX;
    const ry = this.cursorRenderY >= 0 ? this.cursorRenderY : this.cursorY;
    const ux = baseLeft + (rx / this.frameWidth) * drawW;
    const uy = baseTop + (ry / this.frameHeight) * drawH;
    const cx = boxW / 2;
    const cy = boxH / 2;
    const px = cx + (ux - cx) * this.zoom + this.panX;
    const py = cy + (uy - cy) * this.zoom + this.panY;

    let tx = px - 8;
    let ty = py - 8;
    let spriteScale = 1;
    if (this.hasCursorSprite && this.cursorCanvas && this.cursorW > 0 && this.cursorH > 0) {
      spriteScale = Math.max(0.6, Math.min(1.6, drawW / this.frameWidth));
      tx = px - this.cursorHotX * spriteScale;
      ty = py - this.cursorHotY * spriteScale;
    }

    const key = `${tx.toFixed(1)},${ty.toFixed(1)},${spriteScale.toFixed(2)}`;
    if (key === this.lastCursorKey) return;
    this.lastCursorKey = key;
    this.cursorEl.style.display = 'block';
    this.cursorEl.style.transform = `translate3d(${tx.toFixed(1)}px, ${ty.toFixed(1)}px, 0)`;
    if (this.hasCursorSprite && this.cursorCanvas) {
      const sw = Math.max(1, Math.round(this.cursorW * spriteScale));
      const sh = Math.max(1, Math.round(this.cursorH * spriteScale));
      const sizeKey = `${sw}x${sh}`;
      if (sizeKey !== this.lastSpriteSizeKey) {
        this.lastSpriteSizeKey = sizeKey;
        this.cursorCanvas.style.width = `${sw}px`;
        this.cursorCanvas.style.height = `${sh}px`;
        this.cursorEl.style.width = `${sw}px`;
        this.cursorEl.style.height = `${sh}px`;
      }
    }
  }
}
