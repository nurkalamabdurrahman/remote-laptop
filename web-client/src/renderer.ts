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
    };

export class ScreenRenderer {
  private canvas: HTMLCanvasElement;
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
  private statsTimer: number;
  private cursorRafPending = false;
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
  }

  public destroy(): void {
    this.destroyed = true;
    clearInterval(this.statsTimer);
    this.frameQueue = [];
    if (this.cursorEl) this.cursorEl.style.display = 'none';
  }

  public isBusy(): boolean {
    return this.decoding || this.frameQueue.length > 0;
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
      this.panX = panX;
      this.panY = panY;
    }
    this.canvas.style.transform = `translate(${this.panX}px, ${this.panY}px) scale(${this.zoom})`;
    this.onZoomChange?.(this.zoom);
    this.scheduleCursorOverlay();
  }

  public updateCursor(x: number, y: number): void {
    this.cursorX = x;
    this.cursorY = y;
    this.scheduleCursorOverlay();
  }

  private scheduleCursorOverlay(): void {
    if (!this.cursorEl || this.cursorRafPending || this.destroyed) return;
    this.cursorRafPending = true;
    requestAnimationFrame(() => {
      this.cursorRafPending = false;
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

  private ensureCanvasSize(w: number, h: number): void {
    if (w <= 0 || h <= 0) return;
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
    }
  }

  private async flushNextFrame(): Promise<void> {
    if (this.destroyed || this.frameQueue.length === 0) return;
    this.decoding = true;
    const job = this.frameQueue.shift()!;

    try {
      const view = new Uint8Array(
        job.jpeg.buffer as ArrayBuffer,
        job.jpeg.byteOffset,
        job.jpeg.byteLength
      );
      const blob = new Blob([view], { type: 'image/jpeg' });

      if (typeof createImageBitmap === 'function') {
        const bitmap = await createImageBitmap(blob);
        if (this.destroyed) {
          bitmap.close();
          this.decoding = false;
          return;
        }
        this.commitJobWithSource(job, bitmap, bitmap.width, bitmap.height);
        bitmap.close();
      } else {
        await this.commitJobWithFallbackImage(job, blob);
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
    job: FrameJob,
    src: CanvasImageSource,
    srcW: number,
    srcH: number
  ): void {
    if (!this.ctx || this.destroyed) return;
    if (job.kind === 'full') {
      this.ensureCanvasSize(srcW, srcH);
      this.ctx.drawImage(src, 0, 0);
    } else {
      if (this.canvas.width <= 0 || this.canvas.height <= 0) {
        this.ensureCanvasSize(job.fullW, job.fullH);
      }
      const dx = Math.round((job.x / Math.max(1, job.fullW)) * this.canvas.width);
      const dy = Math.round((job.y / Math.max(1, job.fullH)) * this.canvas.height);
      const dw = Math.max(1, Math.round((job.w / Math.max(1, job.fullW)) * this.canvas.width));
      const dh = Math.max(1, Math.round((job.h / Math.max(1, job.fullH)) * this.canvas.height));
      this.ctx.drawImage(src, dx, dy, dw, dh);
    }
    this.positionCursorOverlay();
  }

  private positionCursorOverlay(): void {
    if (!this.cursorEl || this.destroyed) return;
    if (
      this.cursorX < 0 ||
      this.cursorY < 0 ||
      this.frameWidth <= 0 ||
      this.frameHeight <= 0 ||
      this.canvas.width <= 0 ||
      this.canvas.height <= 0
    ) {
      this.cursorEl.style.display = 'none';
      return;
    }

    const boxW = this.canvas.clientWidth;
    const boxH = this.canvas.clientHeight;
    if (boxW <= 0 || boxH <= 0) return;

    const vidAspect = this.canvas.width / this.canvas.height;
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
    const ux = baseLeft + (this.cursorX / this.frameWidth) * drawW;
    const uy = baseTop + (this.cursorY / this.frameHeight) * drawH;
    const cx = boxW / 2;
    const cy = boxH / 2;
    const px = cx + (ux - cx) * this.zoom + this.panX;
    const py = cy + (uy - cy) * this.zoom + this.panY;

    this.cursorEl.style.display = 'block';
    this.cursorEl.style.transform = `translate3d(${Math.round(px - 8)}px, ${Math.round(py - 8)}px, 0)`;
  }

  private commitJobWithFallbackImage(job: FrameJob, blob: Blob): Promise<void> {
    return new Promise((resolve) => {
      const url = URL.createObjectURL(blob);
      const img = new Image();
      img.onload = () => {
        this.commitJobWithSource(job, img, img.naturalWidth || job.fullW, img.naturalHeight || job.fullH);
        URL.revokeObjectURL(url);
        resolve();
      };
      img.onerror = () => {
        URL.revokeObjectURL(url);
        resolve();
      };
      img.src = url;
    });
  }
}
