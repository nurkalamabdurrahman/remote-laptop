import {
  ACTION,
  MOUSE_BTN,
  encodeMouseButton,
  encodeMouseMove,
  encodeMouseScroll,
} from './protocol';
import { ScreenRenderer } from './renderer';

interface TouchTrack {
  x: number;
  y: number;
  originX: number;
  originY: number;
}

export class TouchpadController {
  private surface: HTMLElement;
  private screenPane: HTMLElement;
  private renderer: ScreenRenderer;
  private sendBinary: (buf: ArrayBuffer) => void;
  private deltaEl: HTMLElement | null;

  private touches = new Map<number, TouchTrack>();
  private maxFingers = 0;
  private moved = false;
  private startTime = 0;
  private lastTapTime = 0;
  private holdingDrag = false;
  private sensitivity = 1.6;

  private accDx = 0;
  private accDy = 0;
  private remX = 0;
  private remY = 0;
  private scrollAccX = 0;
  private scrollAccY = 0;
  private minMoveIntervalMs = 16;
  private lastMoveSentAt = 0;
  private rafId: number | null = null;

  // Screen pane pinch-to-zoom, pan & 1x direct cursor control state
  private screenPointers = new Map<number, { x: number; y: number }>();
  private pinchStartDist = 0;
  private pinchStartZoom = 1;
  private panStart: { x: number; y: number; panX: number; panY: number } | null = null;
  private screenTapStart: { x: number; y: number; time: number; moved: boolean } | null = null;
  private screenPrevPos: { x: number; y: number } | null = null;
  private lastScreenTapTime = 0;

  constructor(opts: {
    surface: HTMLElement;
    screenPane: HTMLElement;
    renderer: ScreenRenderer;
    sendBinary: (buf: ArrayBuffer) => void;
    deltaEl: HTMLElement | null;
    minMoveIntervalMs?: number;
  }) {
    this.surface = opts.surface;
    this.screenPane = opts.screenPane;
    this.renderer = opts.renderer;
    this.sendBinary = opts.sendBinary;
    this.deltaEl = opts.deltaEl;
    if (typeof opts.minMoveIntervalMs === 'number') {
      this.minMoveIntervalMs = opts.minMoveIntervalMs;
    }

    this.bindPadEvents();
    this.bindScreenPinchEvents();
  }

  public setMinMoveInterval(ms: number): void {
    this.minMoveIntervalMs = Math.max(8, ms);
  }

  public destroy(): void {
    if (this.rafId !== null) {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
  }

  public getSensitivity(): number {
    return this.sensitivity;
  }

  public adjustSensitivity(delta: number): number {
    this.sensitivity = Math.max(0.6, Math.min(3.5, Number((this.sensitivity + delta).toFixed(1))));
    return this.sensitivity;
  }

  private bindPadEvents(): void {
    this.surface.addEventListener(
      'touchstart',
      (e) => {
        if (this.touches.size === 0 && (e.target as HTMLElement | null)?.closest('button')) {
          return;
        }
        e.preventDefault();
        if (this.touches.size === 0) {
          const now = Date.now();
          this.maxFingers = e.touches.length;
          this.moved = false;
          this.startTime = now;

          // Double-tap & hold -> Drag-and-Drop (PRD 4.2)
          if (e.touches.length === 1 && now - this.lastTapTime < 260) {
            this.holdingDrag = true;
            this.lastTapTime = 0;
            this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
          }
        } else {
          this.maxFingers = Math.max(this.maxFingers, e.touches.length);
        }

        for (let i = 0; i < e.changedTouches.length; i++) {
          const t = e.changedTouches[i];
          this.touches.set(t.identifier, {
            x: t.clientX,
            y: t.clientY,
            originX: t.clientX,
            originY: t.clientY,
          });
        }
      },
      { passive: false }
    );

    this.surface.addEventListener(
      'touchmove',
      (e) => {
        if (this.touches.size === 0 && (e.target as HTMLElement | null)?.closest('button')) {
          return;
        }
        e.preventDefault();
        const count = e.touches.length;

        if (count === 1) {
          const t = e.touches[0];
          const prev = this.touches.get(t.identifier);
          if (prev) {
            const rawDx = t.clientX - prev.x;
            const rawDy = t.clientY - prev.y;
            if (Math.hypot(t.clientX - prev.originX, t.clientY - prev.originY) > 10) {
              this.moved = true;
            }
            const speed = Math.hypot(rawDx, rawDy);
            const gain = this.sensitivity * (1 + Math.min(speed / 28, 0.85));
            this.accDx += rawDx * gain;
            this.accDy += rawDy * gain;
            this.scheduleFlush();

            prev.x = t.clientX;
            prev.y = t.clientY;
          }
        } else if (count >= 2) {
          let sumDx = 0;
          let sumDy = 0;
          let matched = 0;
          for (let i = 0; i < e.touches.length; i++) {
            const t = e.touches[i];
            const prev = this.touches.get(t.identifier);
            if (prev) {
              sumDx += t.clientX - prev.x;
              sumDy += t.clientY - prev.y;
              if (Math.hypot(t.clientX - prev.originX, t.clientY - prev.originY) > 10) {
                this.moved = true;
              }
              prev.x = t.clientX;
              prev.y = t.clientY;
              matched++;
            }
          }
          if (matched > 0) {
            this.scrollAccX += (sumDx / matched) * 4.5;
            this.scrollAccY += (sumDy / matched) * 5.5;
            this.scheduleFlush();
          }
        }
      },
      { passive: false }
    );

    const onTouchEnd = (e: TouchEvent) => {
      if (this.touches.size === 0 && (e.target as HTMLElement | null)?.closest('button')) {
        return;
      }
      for (let i = 0; i < e.changedTouches.length; i++) {
        this.touches.delete(e.changedTouches[i].identifier);
      }
      if (e.touches.length > 0) return;

      if (this.holdingDrag) {
        this.holdingDrag = false;
        this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
        return;
      }

      const elapsed = Date.now() - this.startTime;
      if (!this.moved && elapsed < 180) {
        if (this.maxFingers === 1) {
          this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
          this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
          this.lastTapTime = Date.now();
        } else if (this.maxFingers >= 2) {
          this.sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.DOWN));
          this.sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.UP));
        }
      }
    };

    this.surface.addEventListener('touchend', onTouchEnd);
    this.surface.addEventListener('touchcancel', onTouchEnd);
  }

  private scheduleFlush(): void {
    if (this.rafId === null) {
      this.rafId = requestAnimationFrame(() => this.flush());
    }
  }

  private flush(): void {
    this.rafId = null;

    const now = performance.now();
    const canSendMove = now - this.lastMoveSentAt >= this.minMoveIntervalMs;
    if (canSendMove) {
      const totalX = this.accDx + this.remX;
      const totalY = this.accDy + this.remY;
      const sendX = Math.trunc(totalX);
      const sendY = Math.trunc(totalY);
      this.remX = totalX - sendX;
      this.remY = totalY - sendY;
      this.accDx = 0;
      this.accDy = 0;

      if (sendX !== 0 || sendY !== 0) {
        if (this.deltaEl) this.deltaEl.textContent = `Δ${sendX},${sendY}`;
        this.lastMoveSentAt = now;
        this.sendBinary(encodeMouseMove(sendX, sendY));
      }
    } else if (Math.abs(this.accDx + this.remX) >= 1 || Math.abs(this.accDy + this.remY) >= 1) {
      this.scheduleFlush();
    }

    const sx = Math.trunc(this.scrollAccX);
    const sy = Math.trunc(this.scrollAccY);
    if (Math.abs(sx) >= 24 || Math.abs(sy) >= 24) {
      this.scrollAccX -= sx;
      this.scrollAccY -= sy;
      this.sendBinary(encodeMouseScroll(Math.round(sx * 1.4), Math.round(sy * 1.4)));
    }
  }

  private bindScreenPinchEvents(): void {
    this.screenPane.addEventListener('pointerdown', (e) => {
      if ((e.target as HTMLElement | null)?.closest('button')) {
        return;
      }
      e.preventDefault();
      this.screenPane.setPointerCapture(e.pointerId);
      this.screenPointers.set(e.pointerId, { x: e.clientX, y: e.clientY });

      if (this.screenPointers.size === 2) {
        const pts = Array.from(this.screenPointers.values());
        this.pinchStartDist = Math.max(10, Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y));
        this.pinchStartZoom = this.renderer.getZoom();
        this.panStart = null;
        this.screenTapStart = null;
        this.screenPrevPos = null;
      } else if (this.screenPointers.size === 1) {
        this.screenTapStart = { x: e.clientX, y: e.clientY, time: Date.now(), moved: false };
        this.screenPrevPos = { x: e.clientX, y: e.clientY };
        if (this.renderer.getZoom() > 1) {
          const pan = this.renderer.getPan();
          this.panStart = { x: e.clientX, y: e.clientY, panX: pan.x, panY: pan.y };
        } else {
          this.panStart = null;
        }
      }
    });

    this.screenPane.addEventListener('pointermove', (e) => {
      if (this.screenPointers.has(e.pointerId)) {
        this.screenPointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      }
      if (this.screenPointers.size === 2 && this.pinchStartDist > 0) {
        const pts = Array.from(this.screenPointers.values());
        const dist = Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y);
        const nextZoom = this.pinchStartZoom * (dist / this.pinchStartDist);
        this.renderer.setTransform(nextZoom);
      } else if (this.screenPointers.size === 1) {
        if (
          this.screenTapStart &&
          Math.hypot(e.clientX - this.screenTapStart.x, e.clientY - this.screenTapStart.y) > 10
        ) {
          this.screenTapStart.moved = true;
        }
        if (this.panStart && this.renderer.getZoom() > 1) {
          const dx = e.clientX - this.panStart.x;
          const dy = e.clientY - this.panStart.y;
          this.renderer.setTransform(
            this.renderer.getZoom(),
            this.panStart.panX + dx,
            this.panStart.panY + dy
          );
        } else if (this.renderer.getZoom() === 1 && this.screenPrevPos) {
          const rawDx = e.clientX - this.screenPrevPos.x;
          const rawDy = e.clientY - this.screenPrevPos.y;
          this.screenPrevPos = { x: e.clientX, y: e.clientY };
          const speed = Math.hypot(rawDx, rawDy);
          const gain = this.sensitivity * (1 + Math.min(speed / 28, 0.85));
          this.accDx += rawDx * gain;
          this.accDy += rawDy * gain;
          this.scheduleFlush();
        }
      }
    });

    const onPointerUp = (e: PointerEvent) => {
      const hadTap =
        this.screenPointers.size === 1 &&
        this.screenTapStart &&
        !this.screenTapStart.moved &&
        Date.now() - this.screenTapStart.time < 220;

      this.screenPointers.delete(e.pointerId);
      if (this.screenPointers.size < 2) {
        this.pinchStartDist = 0;
      }
      if (this.screenPointers.size === 0) {
        this.panStart = null;
        this.screenPrevPos = null;
        this.screenTapStart = null;

        if (hadTap) {
          const now = Date.now();
          if (this.renderer.getZoom() > 1 && now - this.lastScreenTapTime < 280) {
            this.lastScreenTapTime = 0;
            this.renderer.setTransform(1, 0, 0);
          } else {
            this.lastScreenTapTime = now;
            if (this.renderer.getZoom() === 1) {
              this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
              this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
            }
          }
        }
      }
    };

    this.screenPane.addEventListener('pointerup', onPointerUp);
    this.screenPane.addEventListener('pointercancel', onPointerUp);
  }
}
