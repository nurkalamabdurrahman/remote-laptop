import { sanitizeTouchDelta } from './inputMath';
import {
  ACTION,
  MOUSE_BTN,
  encodeMouseAbs,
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
  private readonly minScrollIntervalMs = 24;
  private lastScrollSentAt = 0;
  private flushTimerId: number | null = null;

  // Screen pane pinch-to-zoom, pan & cursor control state
  private screenPointers = new Map<number, { x: number; y: number }>();
  private pinchStartDist = 0;
  private pinchStartZoom = 1;
  private panStart: { x: number; y: number; panX: number; panY: number } | null = null;
  private screenTapStart: { x: number; y: number; time: number; moved: boolean } | null = null;
  private screenPrevPos: { x: number; y: number } | null = null;
  private lastScreenTapTime = 0;
  private directTouch = false;
  private longPressTimer: number | null = null;
  private longPressFired = false;
  private screenDragPending = false;
  private screenDragTimer: number | null = null;
  private screenHoldingDrag = false;
  private screenScrollAnchorSent = false;
  private scrollAxis: 'none' | 'x' | 'y' = 'none';
  private twoFingerMode: 'undecided' | 'scroll' | 'zoom' | 'pan' = 'undecided';
  private twoFingerStartMid: { x: number; y: number } | null = null;
  private twoFingerPrevMid: { x: number; y: number } | null = null;
  private twoFingerPanOrigin: { panX: number; panY: number } | null = null;
  private lastAbsSentAt = 0;
  private onHaptic?: (ms: number) => void;
  private onTapFeedback?: (clientX: number, clientY: number, kind: 'left' | 'right') => void;
  private handleWindowBlur = (): void => {
    this.resetAllGestures();
  };

  constructor(opts: {
    surface: HTMLElement;
    screenPane: HTMLElement;
    renderer: ScreenRenderer;
    sendBinary: (buf: ArrayBuffer) => void;
    deltaEl: HTMLElement | null;
    minMoveIntervalMs?: number;
    directTouch?: boolean;
    onHaptic?: (ms: number) => void;
    onTapFeedback?: (clientX: number, clientY: number, kind: 'left' | 'right') => void;
  }) {
    this.surface = opts.surface;
    this.screenPane = opts.screenPane;
    this.renderer = opts.renderer;
    this.sendBinary = opts.sendBinary;
    this.deltaEl = opts.deltaEl;
    this.directTouch = Boolean(opts.directTouch);
    this.onHaptic = opts.onHaptic;
    this.onTapFeedback = opts.onTapFeedback;
    if (typeof opts.minMoveIntervalMs === 'number') {
      this.minMoveIntervalMs = opts.minMoveIntervalMs;
    }

    this.bindPadEvents();
    this.bindScreenPinchEvents();
    window.addEventListener('blur', this.handleWindowBlur);
  }

  public setDirectTouch(enabled: boolean): void {
    if (!enabled && this.screenHoldingDrag) {
      this.screenHoldingDrag = false;
      this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
    }
    this.directTouch = enabled;
    this.cancelLongPress();
    this.cancelDragPending();
  }

  public isDirectTouch(): boolean {
    return this.directTouch;
  }

  private cancelLongPress(): void {
    if (this.longPressTimer !== null) {
      clearTimeout(this.longPressTimer);
      this.longPressTimer = null;
    }
  }

  private cancelDragPending(): void {
    if (this.screenDragTimer !== null) {
      clearTimeout(this.screenDragTimer);
      this.screenDragTimer = null;
    }
    this.screenDragPending = false;
  }

  private resetAllGestures(): void {
    this.cancelLongPress();
    this.cancelDragPending();
    if (this.holdingDrag || this.screenHoldingDrag) {
      this.holdingDrag = false;
      this.screenHoldingDrag = false;
      this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
    }
    if (this.flushTimerId !== null) {
      clearTimeout(this.flushTimerId);
      this.flushTimerId = null;
    }
    this.touches.clear();
    this.screenPointers.clear();
    this.surface.classList.remove('touchpad-active');
    this.accDx = 0;
    this.accDy = 0;
    this.remX = 0;
    this.remY = 0;
    this.scrollAccX = 0;
    this.scrollAccY = 0;
    this.scrollAxis = 'none';
    this.pinchStartDist = 0;
    this.panStart = null;
    this.screenTapStart = null;
    this.screenPrevPos = null;
    this.screenScrollAnchorSent = false;
    this.longPressFired = false;
    this.twoFingerMode = 'undecided';
    this.twoFingerStartMid = null;
    this.twoFingerPrevMid = null;
    this.twoFingerPanOrigin = null;
  }

  public setMinMoveInterval(ms: number): void {
    this.minMoveIntervalMs = Math.max(8, ms);
  }

  public destroy(): void {
    window.removeEventListener('blur', this.handleWindowBlur);
    this.resetAllGestures();
  }

  public getSensitivity(): number {
    return this.sensitivity;
  }

  public setSensitivity(val: number): number {
    this.sensitivity = Math.max(0.6, Math.min(3.5, Number(val.toFixed(1))));
    return this.sensitivity;
  }

  public adjustSensitivity(delta: number): number {
    return this.setSensitivity(this.sensitivity + delta);
  }

  private clearPendingMotion(): void {
    if (this.flushTimerId !== null) {
      clearTimeout(this.flushTimerId);
      this.flushTimerId = null;
    }
    this.accDx = 0;
    this.accDy = 0;
    this.remX = 0;
    this.remY = 0;
  }

  private bindPadEvents(): void {
    this.surface.addEventListener(
      'touchstart',
      (e) => {
        // Prune any stale ghost touch IDs no longer present on screen
        const liveIds = new Set<number>();
        for (let i = 0; i < e.touches.length; i++) {
          liveIds.add(e.touches[i].identifier);
        }
        for (const id of Array.from(this.touches.keys())) {
          if (!liveIds.has(id)) {
            this.touches.delete(id);
          }
        }
        if (this.touches.size === 0 && (e.target as HTMLElement | null)?.closest('button')) {
          return;
        }
        e.preventDefault();
        this.surface.classList.add('touchpad-active');
        if (this.touches.size === 0) {
          const now = Date.now();
          this.maxFingers = e.touches.length;
          this.moved = false;
          this.startTime = now;

          // Double-tap & hold -> Drag-and-Drop (PRD 4.2)
          if (e.touches.length === 1 && now - this.lastTapTime < 260) {
            this.holdingDrag = true;
            this.lastTapTime = 0;
            this.onHaptic?.(12);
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
            const { dx, dy } = sanitizeTouchDelta(rawDx, rawDy);
            if (Math.hypot(t.clientX - prev.originX, t.clientY - prev.originY) > 10) {
              this.moved = true;
            }
            if (dx !== 0 || dy !== 0) {
              const speed = Math.hypot(dx, dy);
              const gain = this.sensitivity * (1 + 0.85 * (speed / (speed + 22)));
              this.accDx += dx * gain;
              this.accDy += dy * gain;
              this.scheduleFlush();
            }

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
      this.clearPendingMotion();
      this.surface.classList.remove('touchpad-active');

      if (this.holdingDrag) {
        this.holdingDrag = false;
        this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
        return;
      }

      const elapsed = Date.now() - this.startTime;
      if (e.type === 'touchend' && !this.moved && elapsed < 180) {
        if (this.maxFingers === 1) {
          this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
          this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
          this.lastTapTime = Date.now();
        } else if (this.maxFingers >= 2) {
          this.onHaptic?.(12);
          this.sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.DOWN));
          this.sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.UP));
        }
      }
    };

    this.surface.addEventListener('touchend', onTouchEnd);
    this.surface.addEventListener('touchcancel', onTouchEnd);
  }

  private scheduleFlush(): void {
    const now = performance.now();
    const movePending = Math.abs(this.accDx + this.remX) >= 1 || Math.abs(this.accDy + this.remY) >= 1;
    const scrollPending = Math.abs(this.scrollAccX) >= 10 || Math.abs(this.scrollAccY) >= 10;
    const canMoveNow = movePending && now - this.lastMoveSentAt >= this.minMoveIntervalMs;
    const canScrollNow = scrollPending && now - this.lastScrollSentAt >= this.minScrollIntervalMs;

    if (canMoveNow || canScrollNow) {
      if (this.flushTimerId !== null) {
        clearTimeout(this.flushTimerId);
        this.flushTimerId = null;
      }
      this.flush();
      return;
    }

    if (this.flushTimerId === null && (movePending || scrollPending)) {
      const waitMove = movePending ? this.minMoveIntervalMs - (now - this.lastMoveSentAt) : Infinity;
      const waitScroll = scrollPending
        ? this.minScrollIntervalMs - (now - this.lastScrollSentAt)
        : Infinity;
      const wait = Math.max(1, Math.ceil(Math.min(waitMove, waitScroll)));
      this.flushTimerId = window.setTimeout(() => {
        this.flushTimerId = null;
        this.flush();
      }, wait);
    }
  }

  private flush(): void {
    const now = performance.now();
    if (now - this.lastMoveSentAt >= this.minMoveIntervalMs) {
      const totalX = this.accDx + this.remX;
      const totalY = this.accDy + this.remY;
      const sendX = Math.max(-160, Math.min(160, Math.trunc(totalX)));
      const sendY = Math.max(-160, Math.min(160, Math.trunc(totalY)));
      this.remX = totalX - Math.trunc(totalX);
      this.remY = totalY - Math.trunc(totalY);
      this.accDx = 0;
      this.accDy = 0;

      if (sendX !== 0 || sendY !== 0) {
        if (this.deltaEl) this.deltaEl.textContent = `Δ${sendX},${sendY}`;
        this.lastMoveSentAt = now;
        this.sendBinary(encodeMouseMove(sendX, sendY));
      }
    }

    if (now - this.lastScrollSentAt >= this.minScrollIntervalMs) {
      const sx = Math.trunc(this.scrollAccX);
      const sy = Math.trunc(this.scrollAccY);
      if (Math.abs(sx) >= 10 || Math.abs(sy) >= 10) {
        this.scrollAccX -= sx;
        this.scrollAccY -= sy;
        const outX = Math.max(-240, Math.min(240, Math.round(sx)));
        const outY = Math.max(-240, Math.min(240, Math.round(sy)));
        this.lastScrollSentAt = now;
        this.sendBinary(encodeMouseScroll(outX, outY));
      }
    }

    const movePending = Math.abs(this.accDx + this.remX) >= 1 || Math.abs(this.accDy + this.remY) >= 1;
    const scrollPending = Math.abs(this.scrollAccX) >= 10 || Math.abs(this.scrollAccY) >= 10;
    if (this.flushTimerId === null && (movePending || scrollPending)) {
      const waitMove = movePending ? this.minMoveIntervalMs - (now - this.lastMoveSentAt) : Infinity;
      const waitScroll = scrollPending
        ? this.minScrollIntervalMs - (now - this.lastScrollSentAt)
        : Infinity;
      const wait = Math.max(1, Math.ceil(Math.min(waitMove, waitScroll)));
      this.flushTimerId = window.setTimeout(() => {
        this.flushTimerId = null;
        this.flush();
      }, wait);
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
        this.cancelLongPress();
        this.cancelDragPending();
        this.longPressFired = false;
        this.scrollAccX = 0;
        this.scrollAccY = 0;
        this.scrollAxis = 'none';
        if (this.screenHoldingDrag) {
          this.screenHoldingDrag = false;
          this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
        }
        const pts = Array.from(this.screenPointers.values());
        this.pinchStartDist = Math.max(10, Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y));
        this.pinchStartZoom = this.renderer.getZoom();
        const mid = { x: (pts[0].x + pts[1].x) / 2, y: (pts[0].y + pts[1].y) / 2 };
        this.twoFingerStartMid = mid;
        this.twoFingerPrevMid = mid;
        const pan = this.renderer.getPan();
        this.twoFingerPanOrigin = { panX: pan.x, panY: pan.y };
        this.twoFingerMode = this.directTouch
          ? this.renderer.getZoom() > 1
            ? 'pan'
            : 'scroll'
          : 'undecided';
        this.panStart = null;
        this.screenTapStart = null;
        this.screenPrevPos = null;
      } else if (this.screenPointers.size === 1) {
        this.cancelDragPending();
        this.longPressFired = false;
        this.screenScrollAnchorSent = false;
        this.screenHoldingDrag = false;
        this.scrollAccX = 0;
        this.scrollAccY = 0;
        this.scrollAxis = 'none';
        this.screenTapStart = { x: e.clientX, y: e.clientY, time: Date.now(), moved: false };
        this.screenPrevPos = { x: e.clientX, y: e.clientY };
        if (!this.directTouch && this.renderer.getZoom() > 1) {
          const pan = this.renderer.getPan();
          this.panStart = { x: e.clientX, y: e.clientY, panX: pan.x, panY: pan.y };
        } else {
          this.panStart = null;
        }
        if (this.directTouch) {
          const startX = e.clientX;
          const startY = e.clientY;
          const now = Date.now();
          if (now - this.lastScreenTapTime < 280) {
            this.screenDragPending = true;
            this.lastScreenTapTime = 0;
            this.screenDragTimer = window.setTimeout(() => {
              this.screenDragTimer = null;
              if (!this.screenDragPending || this.screenPointers.size !== 1) return;
              const pt = this.renderer.clientToDesktopCoords(startX, startY);
              if (!pt) return;
              this.screenDragPending = false;
              this.screenHoldingDrag = true;
              this.renderer.updateCursor(pt.x, pt.y);
              this.sendBinary(encodeMouseAbs(pt.x, pt.y));
              this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
              this.onHaptic?.(12);
            }, 130);
            return;
          }
          this.cancelLongPress();
          this.longPressTimer = window.setTimeout(() => {
            this.longPressTimer = null;
            if (
              this.screenPointers.size !== 1 ||
              !this.screenTapStart ||
              this.screenTapStart.moved ||
              this.screenHoldingDrag ||
              this.screenDragPending
            ) {
              return;
            }
            const pt = this.renderer.clientToDesktopCoords(startX, startY);
            if (!pt) return;
            this.longPressFired = true;
            this.renderer.updateCursor(pt.x, pt.y);
            this.sendBinary(encodeMouseAbs(pt.x, pt.y));
            this.sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.DOWN));
            this.sendBinary(encodeMouseButton(MOUSE_BTN.RIGHT, ACTION.UP));
            this.onHaptic?.(18);
            this.onTapFeedback?.(startX, startY, 'right');
          }, 420);
        }
      }
    });

    this.screenPane.addEventListener('pointermove', (e) => {
      if (!this.screenPointers.has(e.pointerId)) {
        return;
      }
      this.screenPointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      if (this.screenPointers.size === 2) {
        this.cancelLongPress();
        const pts = Array.from(this.screenPointers.values());
        const dist = Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y);
        const mid = { x: (pts[0].x + pts[1].x) / 2, y: (pts[0].y + pts[1].y) / 2 };

        if (this.directTouch) {
          if (
            this.twoFingerMode === 'pan' &&
            this.twoFingerStartMid &&
            this.twoFingerPanOrigin &&
            this.renderer.getZoom() > 1
          ) {
            this.renderer.setTransform(
              this.renderer.getZoom(),
              this.twoFingerPanOrigin.panX + (mid.x - this.twoFingerStartMid.x),
              this.twoFingerPanOrigin.panY + (mid.y - this.twoFingerStartMid.y)
            );
          } else if (this.twoFingerPrevMid) {
            this.scrollAccX += (mid.x - this.twoFingerPrevMid.x) * 5.0;
            this.scrollAccY += (mid.y - this.twoFingerPrevMid.y) * 6.5;
            this.scheduleFlush();
          }
        } else {
          if (this.twoFingerMode === 'undecided' && this.twoFingerStartMid) {
            if (Math.abs(dist - this.pinchStartDist) >= 28) {
              this.twoFingerMode = 'zoom';
            } else if (
              Math.hypot(mid.x - this.twoFingerStartMid.x, mid.y - this.twoFingerStartMid.y) >= 14
            ) {
              this.twoFingerMode = 'scroll';
            }
          }
          if (this.twoFingerMode === 'zoom' && this.pinchStartDist > 0) {
            const nextZoom = this.pinchStartZoom * (dist / this.pinchStartDist);
            this.renderer.setTransform(nextZoom);
          } else if (this.twoFingerMode === 'scroll' && this.twoFingerPrevMid) {
            this.scrollAccX += (mid.x - this.twoFingerPrevMid.x) * 4.5;
            this.scrollAccY += (mid.y - this.twoFingerPrevMid.y) * 5.5;
            this.scheduleFlush();
          }
        }
        this.twoFingerPrevMid = mid;
      } else if (this.screenPointers.size === 1) {
        if (
          this.screenTapStart &&
          Math.hypot(e.clientX - this.screenTapStart.x, e.clientY - this.screenTapStart.y) > 10
        ) {
          this.screenTapStart.moved = true;
          this.cancelLongPress();
        }
        if (
          this.directTouch &&
          this.screenDragPending &&
          this.screenTapStart &&
          Math.hypot(e.clientX - this.screenTapStart.x, e.clientY - this.screenTapStart.y) > 8
        ) {
          const pt = this.renderer.clientToDesktopCoords(
            this.screenTapStart.x,
            this.screenTapStart.y
          );
          this.cancelDragPending();
          if (pt) {
            this.screenHoldingDrag = true;
            this.renderer.updateCursor(pt.x, pt.y);
            this.sendBinary(encodeMouseAbs(pt.x, pt.y));
            this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
            this.onHaptic?.(12);
          }
        }
        if (this.directTouch) {
          if (this.screenHoldingDrag) {
            const now = performance.now();
            if (now - this.lastAbsSentAt >= this.minMoveIntervalMs) {
              const pt = this.renderer.clientToDesktopCoords(e.clientX, e.clientY);
              if (pt) {
                this.lastAbsSentAt = now;
                this.renderer.updateCursor(pt.x, pt.y);
                this.sendBinary(encodeMouseAbs(pt.x, pt.y));
              }
            }
          } else if (
            !this.longPressFired &&
            !this.screenDragPending &&
            this.screenPrevPos &&
            this.screenTapStart?.moved
          ) {
            if (!this.screenScrollAnchorSent) {
              const startPt = this.renderer.clientToDesktopCoords(
                this.screenTapStart.x,
                this.screenTapStart.y
              );
              if (startPt) {
                this.sendBinary(encodeMouseAbs(startPt.x, startPt.y));
              }
              this.screenScrollAnchorSent = true;
            }
            if (this.scrollAxis === 'none') {
              const adx = Math.abs(e.clientX - this.screenTapStart.x);
              const ady = Math.abs(e.clientY - this.screenTapStart.y);
              this.scrollAxis = ady >= adx ? 'y' : 'x';
            }
            const rawDx = e.clientX - this.screenPrevPos.x;
            const rawDy = e.clientY - this.screenPrevPos.y;
            if (this.scrollAxis === 'y') {
              this.scrollAccY += rawDy * 3.2;
            } else {
              this.scrollAccX += rawDx * 3.0;
            }
            this.scheduleFlush();
          }
          this.screenPrevPos = { x: e.clientX, y: e.clientY };
        } else if (this.panStart && this.renderer.getZoom() > 1) {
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
          const { dx, dy } = sanitizeTouchDelta(rawDx, rawDy);
          if (dx !== 0 || dy !== 0) {
            const speed = Math.hypot(dx, dy);
            const gain = this.sensitivity * (1 + 0.85 * (speed / (speed + 22)));
            this.accDx += dx * gain;
            this.accDy += dy * gain;
            this.scheduleFlush();
          }
        }
      }
    });

    const onPointerUp = (e: PointerEvent) => {
      this.cancelLongPress();
      const wasDragPending = this.screenDragPending;
      this.cancelDragPending();
      const tapStart = this.screenTapStart;
      const hadTap =
        this.screenPointers.size === 1 &&
        !this.longPressFired &&
        !this.screenHoldingDrag &&
        tapStart !== null &&
        (!tapStart.moved || wasDragPending) &&
        Date.now() - tapStart.time < 260;

      this.screenPointers.delete(e.pointerId);
      if (this.screenPointers.size < 2) {
        this.pinchStartDist = 0;
      }
      if (this.screenPointers.size === 0) {
        if (this.screenHoldingDrag) {
          this.screenHoldingDrag = false;
          this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
        } else if (
          this.directTouch &&
          (Math.abs(this.scrollAccX) >= 6 || Math.abs(this.scrollAccY) >= 6)
        ) {
          const outX = Math.max(-240, Math.min(240, Math.round(this.scrollAccX)));
          const outY = Math.max(-240, Math.min(240, Math.round(this.scrollAccY)));
          this.sendBinary(encodeMouseScroll(outX, outY));
        }
        const wasLongPress = this.longPressFired;
        this.longPressFired = false;
        this.panStart = null;
        this.screenPrevPos = null;
        this.screenTapStart = null;
        this.screenScrollAnchorSent = false;
        this.clearPendingMotion();
        this.scrollAccX = 0;
        this.scrollAccY = 0;
        this.scrollAxis = 'none';
        this.twoFingerMode = 'undecided';
        this.twoFingerStartMid = null;
        this.twoFingerPrevMid = null;
        this.twoFingerPanOrigin = null;

        if (e.type === 'pointerup' && hadTap && !wasLongPress) {
          if (this.directTouch) {
            const pt = this.renderer.clientToDesktopCoords(e.clientX, e.clientY);
            if (pt) {
              this.renderer.updateCursor(pt.x, pt.y);
              this.sendBinary(encodeMouseAbs(pt.x, pt.y));
              this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.DOWN));
              this.sendBinary(encodeMouseButton(MOUSE_BTN.LEFT, ACTION.UP));
              this.lastScreenTapTime = wasDragPending ? 0 : Date.now();
              this.onHaptic?.(8);
              this.onTapFeedback?.(e.clientX, e.clientY, 'left');
            }
          } else {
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
      }
    };

    this.screenPane.addEventListener('pointerup', onPointerUp);
    this.screenPane.addEventListener('pointercancel', onPointerUp);
    this.screenPane.addEventListener('lostpointercapture', onPointerUp);
  }
}
