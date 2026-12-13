import { useEffect, useRef, useState } from 'react';
import { Keyboard, Volume2, VolumeX } from 'lucide-react';
import { StreamQuality } from '../types';

export type LayoutMode = 'split' | 'screen' | 'pad';

interface UnifiedRemoteViewProps {
  layoutMode: LayoutMode;
  screenPermitted: boolean;
  inputPermitted: boolean;
  hostStreaming: boolean;
  rtcStream: MediaStream | null;
  rtcVideoReady: boolean;
  onRtcPlaying: () => void;
  streamSource: 'auto' | 'webrtc' | 'native';
  onChangeSource: (src: 'auto' | 'webrtc' | 'native') => void;
  onRequestWebRtc: () => void;
  streamQuality: StreamQuality;
  onCycleQuality: () => void;
  rttMs: number | null;
  registerFrameDrawer: (fn: ((blob: Blob, onDrawn?: () => void) => void) | null) => void;
  kbOpen: boolean;
  onOpenKeyboard: () => void;
  send: (payload: Record<string, unknown>) => boolean;
}

export function UnifiedRemoteView({
  layoutMode,
  screenPermitted,
  inputPermitted,
  hostStreaming,
  rtcStream,
  rtcVideoReady,
  onRtcPlaying,
  streamSource,
  onChangeSource,
  onRequestWebRtc,
  streamQuality,
  onCycleQuality,
  rttMs,
  registerFrameDrawer,
  kbOpen,
  onOpenKeyboard,
  send,
}: UnifiedRemoteViewProps) {
  // Screen refs & state
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const mediaElRef = useRef<HTMLElement | null>(null);
  const drawingBusyRef = useRef(false);

  const [hasNativeFrame, setHasNativeFrame] = useState(false);
  const [muted, setMuted] = useState(true);
  const [zoom, setZoom] = useState<1 | 2>(1);
  const [pan, setPan] = useState<{ x: number; y: number }>({ x: 0, y: 0 });
  const [interactMode, setInteractMode] = useState<'tap' | 'pan'>('tap');

  const screenTouchRef = useRef<{
    x: number;
    y: number;
    panX: number;
    panY: number;
    moved: boolean;
  } | null>(null);
  const longPressTimerRef = useRef<number | null>(null);
  const lastScreenTapRef = useRef<{ time: number; nx: number; ny: number }>({
    time: 0,
    nx: 0,
    ny: 0,
  });

  // Pad refs & state (delta updated via DOM ref for 0 React re-renders while dragging)
  const [sensitivity, setSensitivity] = useState(1.6);
  const [dragLock, setDragLock] = useState(false);
  const deltaTextRef = useRef<HTMLSpanElement | null>(null);

  const padTouchesRef = useRef<
    Map<number, { x: number; y: number; originX: number; originY: number }>
  >(new Map());
  const padGestureRef = useRef<{
    maxFingers: number;
    moved: boolean;
    startTime: number;
  }>({
    maxFingers: 0,
    moved: false,
    startTime: 0,
  });
  const lastPadTapTimeRef = useRef(0);

  // Sub-pixel accumulators + rAF batching + high-RTT pacing
  const moveAccRef = useRef({ dx: 0, dy: 0, remX: 0, remY: 0 });
  const scrollAccRef = useRef({ dx: 0, dy: 0 });
  const padRafRef = useRef<number | null>(null);
  const lastPadSendTsRef = useRef(0);
  const rttRef = useRef(rttMs);
  rttRef.current = rttMs;

  const usingWebRtc =
    (streamSource === 'webrtc' || (streamSource === 'auto' && hostStreaming)) &&
    Boolean(rtcStream);
  const showRtcVideo = usingWebRtc && rtcVideoReady;

  useEffect(() => {
    const el = videoRef.current;
    if (el && rtcStream) {
      if (el.srcObject !== rtcStream) {
        el.srcObject = rtcStream;
      }
      el.play().catch(() => {});
    }
  }, [rtcStream, layoutMode]);

  useEffect(() => {
    if (zoom === 1) {
      setPan({ x: 0, y: 0 });
      setInteractMode('tap');
    }
  }, [zoom]);

  // Zero-rerender binary WebP/JPEG canvas drawer with ImageBitmap + ObjectURL fallback
  useEffect(() => {
    if (layoutMode === 'pad') {
      registerFrameDrawer(null);
      return;
    }

    const drawWithImageFallback = (blob: Blob, canvas: HTMLCanvasElement) =>
      new Promise<void>((resolve) => {
        const url = URL.createObjectURL(blob);
        const img = new Image();
        img.onload = () => {
          if (canvas.width !== img.naturalWidth || canvas.height !== img.naturalHeight) {
            canvas.width = img.naturalWidth;
            canvas.height = img.naturalHeight;
          }
          const ctx = canvas.getContext('2d');
          if (ctx) ctx.drawImage(img, 0, 0);
          URL.revokeObjectURL(url);
          setHasNativeFrame((prev) => (prev ? prev : true));
          resolve();
        };
        img.onerror = () => {
          URL.revokeObjectURL(url);
          resolve();
        };
        img.src = url;
      });

    const drawBlob = async (blob: Blob, onDrawn?: () => void) => {
      if (drawingBusyRef.current) {
        onDrawn?.();
        return;
      }
      const canvas = canvasRef.current;
      if (!canvas) {
        onDrawn?.();
        return;
      }
      drawingBusyRef.current = true;
      try {
        if (typeof createImageBitmap === 'function') {
          const bitmap = await createImageBitmap(blob);
          if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
            canvas.width = bitmap.width;
            canvas.height = bitmap.height;
          }
          const ctx = canvas.getContext('2d');
          if (ctx) ctx.drawImage(bitmap, 0, 0);
          bitmap.close();
          setHasNativeFrame((prev) => (prev ? prev : true));
        } else {
          await drawWithImageFallback(blob, canvas);
        }
      } catch {
        try {
          await drawWithImageFallback(blob, canvas);
        } catch {}
      } finally {
        drawingBusyRef.current = false;
        onDrawn?.();
      }
    };

    registerFrameDrawer(drawBlob);
    return () => registerFrameDrawer(null);
  }, [layoutMode, registerFrameDrawer]);

  // --- SCREEN TOUCH HANDLERS ---
  const computeNormalizedPoint = (clientX: number, clientY: number) => {
    const el = showRtcVideo ? videoRef.current : canvasRef.current || mediaElRef.current;
    if (!el) return null;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const nx = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const ny = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
    return { nx, ny };
  };

  const handleScreenPointerDown = (e: React.PointerEvent) => {
    if (!screenPermitted) return;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    screenTouchRef.current = {
      x: e.clientX,
      y: e.clientY,
      panX: pan.x,
      panY: pan.y,
      moved: false,
    };

    if (interactMode === 'tap' && inputPermitted) {
      const pt = computeNormalizedPoint(e.clientX, e.clientY);
      if (pt) {
        longPressTimerRef.current = window.setTimeout(() => {
          if (screenTouchRef.current && !screenTouchRef.current.moved) {
            send({
              type: 'mouse_click',
              button: 'right',
              action: 'click',
              nx: pt.nx,
              ny: pt.ny,
            });
            screenTouchRef.current = null;
          }
        }, 450);
      }
    }
  };

  const handleScreenPointerMove = (e: React.PointerEvent) => {
    const start = screenTouchRef.current;
    if (!start) return;
    const dx = e.clientX - start.x;
    const dy = e.clientY - start.y;
    if (Math.hypot(dx, dy) > 8) {
      start.moved = true;
      if (longPressTimerRef.current) {
        clearTimeout(longPressTimerRef.current);
        longPressTimerRef.current = null;
      }
    }
    if (interactMode === 'pan' && zoom > 1) {
      setPan({ x: start.panX + dx, y: start.panY + dy });
    }
  };

  const handleScreenPointerUp = (e: React.PointerEvent) => {
    if (longPressTimerRef.current) {
      clearTimeout(longPressTimerRef.current);
      longPressTimerRef.current = null;
    }
    const start = screenTouchRef.current;
    screenTouchRef.current = null;
    if (!start || start.moved) return;

    if (interactMode === 'tap' && inputPermitted) {
      const pt = computeNormalizedPoint(e.clientX, e.clientY);
      if (!pt) return;
      const now = Date.now();
      const isDouble =
        now - lastScreenTapRef.current.time < 280 &&
        Math.hypot(pt.nx - lastScreenTapRef.current.nx, pt.ny - lastScreenTapRef.current.ny) < 0.04;

      if (isDouble) {
        send({
          type: 'mouse_click',
          button: 'left',
          action: 'dblclick',
          nx: pt.nx,
          ny: pt.ny,
        });
        lastScreenTapRef.current = { time: 0, nx: 0, ny: 0 };
      } else {
        send({
          type: 'mouse_click',
          button: 'left',
          action: 'click',
          nx: pt.nx,
          ny: pt.ny,
        });
        lastScreenTapRef.current = { time: now, nx: pt.nx, ny: pt.ny };
      }
    }
  };

  // --- TRACKPAD TOUCH HANDLERS (zero React re-renders + sub-pixel + rAF batching) ---
  const flushPadFrame = () => {
    padRafRef.current = null;

    const minInterval = rttRef.current !== null && rttRef.current > 60 ? 28 : 0;
    const now = performance.now();
    if (minInterval > 0 && now - lastPadSendTsRef.current < minInterval) {
      padRafRef.current = requestAnimationFrame(flushPadFrame);
      return;
    }

    const m = moveAccRef.current;
    const totalX = m.dx + m.remX;
    const totalY = m.dy + m.remY;
    const sendX = Math.trunc(totalX);
    const sendY = Math.trunc(totalY);
    m.remX = totalX - sendX;
    m.remY = totalY - sendY;
    m.dx = 0;
    m.dy = 0;

    let sentSomething = false;
    if (sendX !== 0 || sendY !== 0) {
      if (deltaTextRef.current) {
        deltaTextRef.current.textContent = `Δ${sendX},${sendY}`;
      }
      send({ type: 'mouse_move_rel', dx: sendX, dy: sendY });
      sentSomething = true;
    }

    const s = scrollAccRef.current;
    const scrollX = Math.trunc(s.dx);
    const scrollY = Math.trunc(s.dy);
    if (Math.abs(scrollX) >= 4 || Math.abs(scrollY) >= 4) {
      s.dx -= scrollX;
      s.dy -= scrollY;
      send({ type: 'mouse_scroll', dx: scrollX, dy: scrollY });
      sentSomething = true;
    }

    if (sentSomething) {
      lastPadSendTsRef.current = now;
    }
  };

  const schedulePadFlush = () => {
    if (!padRafRef.current) {
      padRafRef.current = requestAnimationFrame(flushPadFrame);
    }
  };

  const handlePadTouchStart = (e: React.TouchEvent) => {
    if (!inputPermitted) return;
    if (padTouchesRef.current.size === 0) {
      padGestureRef.current = {
        maxFingers: e.touches.length,
        moved: false,
        startTime: Date.now(),
      };
    } else {
      padGestureRef.current.maxFingers = Math.max(
        padGestureRef.current.maxFingers,
        e.touches.length
      );
    }

    for (let i = 0; i < e.changedTouches.length; i++) {
      const t = e.changedTouches[i];
      padTouchesRef.current.set(t.identifier, {
        x: t.clientX,
        y: t.clientY,
        originX: t.clientX,
        originY: t.clientY,
      });
    }
  };

  const handlePadTouchMove = (e: React.TouchEvent) => {
    if (!inputPermitted) return;
    const count = e.touches.length;

    if (count === 1) {
      const t = e.touches[0];
      const prev = padTouchesRef.current.get(t.identifier);
      if (prev) {
        const rawDx = t.clientX - prev.x;
        const rawDy = t.clientY - prev.y;
        if (Math.hypot(t.clientX - prev.originX, t.clientY - prev.originY) > 10) {
          padGestureRef.current.moved = true;
        }
        const speed = Math.hypot(rawDx, rawDy);
        const gain = sensitivity * (1 + Math.min(speed / 28, 0.85));
        moveAccRef.current.dx += rawDx * gain;
        moveAccRef.current.dy += rawDy * gain;
        schedulePadFlush();

        prev.x = t.clientX;
        prev.y = t.clientY;
      }
    } else if (count >= 2) {
      let sumDx = 0;
      let sumDy = 0;
      let matched = 0;
      for (let i = 0; i < e.touches.length; i++) {
        const t = e.touches[i];
        const prev = padTouchesRef.current.get(t.identifier);
        if (prev) {
          sumDx += t.clientX - prev.x;
          sumDy += t.clientY - prev.y;
          if (Math.hypot(t.clientX - prev.originX, t.clientY - prev.originY) > 10) {
            padGestureRef.current.moved = true;
          }
          prev.x = t.clientX;
          prev.y = t.clientY;
          matched++;
        }
      }
      if (matched > 0) {
        scrollAccRef.current.dx += (sumDx / matched) * 4.5;
        scrollAccRef.current.dy += (sumDy / matched) * 5.5;
        schedulePadFlush();
      }
    }
  };

  const handlePadTouchEnd = (e: React.TouchEvent) => {
    for (let i = 0; i < e.changedTouches.length; i++) {
      padTouchesRef.current.delete(e.changedTouches[i].identifier);
    }

    if (e.touches.length === 0) {
      const g = padGestureRef.current;
      const elapsed = Date.now() - g.startTime;
      if (!g.moved && elapsed < 280) {
        if (g.maxFingers === 1) {
          const now = Date.now();
          if (now - lastPadTapTimeRef.current < 260) {
            send({ type: 'mouse_click', button: 'left', action: 'dblclick' });
            lastPadTapTimeRef.current = 0;
          } else {
            send({ type: 'mouse_click', button: 'left', action: 'click' });
            lastPadTapTimeRef.current = now;
          }
        } else if (g.maxFingers >= 2) {
          send({ type: 'mouse_click', button: 'right', action: 'click' });
        }
      }
    }
  };

  const toggleDragLock = () => {
    const next = !dragLock;
    setDragLock(next);
    send({ type: 'mouse_click', button: 'left', action: next ? 'down' : 'up' });
  };

  const adjustSensitivity = (delta: number) => {
    setSensitivity((prev) =>
      Math.max(0.6, Math.min(3.4, Number((prev + delta).toFixed(1))))
    );
  };

  return (
    <div className={`unified-workspace mode-${layoutMode}`}>
      {/* SCREEN PANEL */}
      {layoutMode !== 'pad' && (
        <section className="unified-screen-pane">
          <div className="screen-mini-bar">
            <div style={{ display: 'flex', gap: 4 }}>
              <button
                className={`btn btn-xs ${showRtcVideo ? 'btn-active' : ''}`}
                onClick={() => {
                  onChangeSource('webrtc');
                  onRequestWebRtc();
                }}
              >
                RTC
              </button>
              <button
                className={`btn btn-xs ${!showRtcVideo ? 'btn-active' : ''}`}
                onClick={() => onChangeSource('native')}
              >
                SNAP
              </button>
              <button
                className="btn btn-xs mono"
                onClick={onCycleQuality}
                title="Cycle stream quality (FAST / BAL / HD)"
              >
                {streamQuality.toUpperCase()}
              </button>
            </div>

            <div style={{ display: 'flex', gap: 4 }}>
              <button
                className={`btn btn-xs ${zoom === 2 ? 'btn-invert' : ''}`}
                onClick={() => setZoom((z) => (z === 1 ? 2 : 1))}
              >
                {zoom}X
              </button>
              {zoom > 1 && (
                <button
                  className={`btn btn-xs ${interactMode === 'pan' ? 'btn-active' : ''}`}
                  onClick={() =>
                    setInteractMode((m) => (m === 'tap' ? 'pan' : 'tap'))
                  }
                >
                  {interactMode === 'pan' ? 'PAN' : 'TAP'}
                </button>
              )}
              <button
                className={`btn btn-xs ${!muted ? 'btn-active' : ''}`}
                onClick={() => setMuted((m) => !m)}
                aria-label="Toggle audio"
              >
                {muted ? <VolumeX size={12} /> : <Volume2 size={12} />}
              </button>
            </div>
          </div>

          <div
            className="screen-viewport"
            onPointerDown={handleScreenPointerDown}
            onPointerMove={handleScreenPointerMove}
            onPointerUp={handleScreenPointerUp}
          >
            {!screenPermitted ? (
              <div className="mono blocked-banner">
                SCREEN ACCESS BLOCKED BY HOST
              </div>
            ) : (
              <>
                {!showRtcVideo && (
                  <canvas
                    ref={(el) => {
                      canvasRef.current = el;
                      mediaElRef.current = el;
                    }}
                    style={{
                      width: '100%',
                      height: '100%',
                      objectFit: 'contain',
                      display: 'block',
                      transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})`,
                      transformOrigin: 'center center',
                      pointerEvents: 'none',
                    }}
                  />
                )}

                {rtcStream && (
                  <video
                    ref={(el) => {
                      videoRef.current = el;
                      if (showRtcVideo) mediaElRef.current = el;
                    }}
                    autoPlay
                    playsInline
                    muted={muted}
                    onPlaying={() => {
                      if (
                        videoRef.current &&
                        videoRef.current.videoWidth > 0 &&
                        !rtcVideoReady
                      ) {
                        onRtcPlaying();
                      }
                    }}
                    onLoadedData={() => {
                      if (
                        videoRef.current &&
                        videoRef.current.videoWidth > 0 &&
                        !rtcVideoReady
                      ) {
                        onRtcPlaying();
                      }
                    }}
                    style={
                      showRtcVideo
                        ? {
                            width: '100%',
                            height: '100%',
                            objectFit: 'contain',
                            transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})`,
                            transformOrigin: 'center center',
                            pointerEvents: 'none',
                          }
                        : {
                            position: 'absolute',
                            width: 1,
                            height: 1,
                            opacity: 0,
                            pointerEvents: 'none',
                          }
                    }
                  />
                )}

                {!showRtcVideo && !hasNativeFrame && (
                  <div
                    className="mono"
                    style={{
                      position: 'absolute',
                      top: 8,
                      left: 8,
                      padding: '4px 8px',
                      background: 'rgba(10, 10, 10, 0.85)',
                      border: '1px solid #F2F2ED',
                      color: '#F2F2ED',
                      fontSize: 10,
                      pointerEvents: 'none',
                    }}
                  >
                    {hostStreaming ? 'SYNCING HOST STREAM...' : 'CONNECTING SCREEN...'}
                  </div>
                )}
              </>
            )}
          </div>
        </section>
      )}

      {/* RIGHT / BOTTOM CONTROL COLUMN: ACTION BAR + TRACKPAD */}
      <section className="unified-pad-pane">
        <div className="action-divider-bar">
          <button
            className="btn action-btn"
            disabled={!inputPermitted}
            onClick={() =>
              send({ type: 'mouse_click', button: 'left', action: 'click' })
            }
          >
            L-CLK
          </button>
          <button
            className={`btn action-btn ${dragLock ? 'btn-active' : ''}`}
            disabled={!inputPermitted}
            onClick={toggleDragLock}
          >
            {dragLock ? 'DRAG*' : 'DRAG'}
          </button>
          <button
            className="btn action-btn"
            disabled={!inputPermitted}
            onClick={() =>
              send({ type: 'mouse_click', button: 'right', action: 'click' })
            }
          >
            R-CLK
          </button>
          <button
            className={`btn action-btn ${kbOpen ? 'btn-active' : 'btn-invert'}`}
            disabled={!inputPermitted}
            onClick={onOpenKeyboard}
          >
            <Keyboard size={13} /> KB
          </button>
        </div>

        {layoutMode !== 'screen' && (
          <div
            className="trackpad-surface"
            onTouchStart={handlePadTouchStart}
            onTouchMove={handlePadTouchMove}
            onTouchEnd={handlePadTouchEnd}
          >
            {!inputPermitted ? (
              <div className="mono blocked-banner">
                INPUT ACCESS BLOCKED BY HOST
              </div>
            ) : (
              <>
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 6,
                    pointerEvents: 'none',
                  }}
                >
                  <span className="label-xs">
                    PAD // 1F TAP · 2F SCROLL/R-CLK
                  </span>
                  <span
                    ref={deltaTextRef}
                    className="mono"
                    style={{ fontSize: 10, color: 'var(--muted)' }}
                  >
                    Δ0,0
                  </span>
                </div>

                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 6,
                  }}
                  onTouchStart={(e) => e.stopPropagation()}
                >
                  <span className="label-xs">SENS {sensitivity.toFixed(1)}X</span>
                  <div style={{ display: 'flex', gap: 4 }}>
                    <button
                      className="btn btn-xs"
                      onClick={() => adjustSensitivity(-0.2)}
                      aria-label="Decrease sensitivity"
                    >
                      -
                    </button>
                    <button
                      className="btn btn-xs"
                      onClick={() => adjustSensitivity(0.2)}
                      aria-label="Increase sensitivity"
                    >
                      +
                    </button>
                  </div>
                </div>
              </>
            )}
          </div>
        )}
      </section>
    </div>
  );
}
