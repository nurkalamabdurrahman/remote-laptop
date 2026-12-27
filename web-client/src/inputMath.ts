export function clampPan(
  zoom: number,
  panX: number,
  panY: number,
  boxW: number,
  boxH: number
): { panX: number; panY: number } {
  const z = Math.max(1, Math.min(3.5, zoom));
  if (z <= 1) {
    return { panX: 0, panY: 0 };
  }
  if (boxW <= 0 || boxH <= 0) {
    return { panX, panY };
  }
  const maxPanX = Math.max(0, (boxW * (z - 1)) / 2);
  const maxPanY = Math.max(0, (boxH * (z - 1)) / 2);
  return {
    panX: Math.max(-maxPanX, Math.min(maxPanX, panX)),
    panY: Math.max(-maxPanY, Math.min(maxPanY, panY)),
  };
}

export function mapClientToDesktop(
  localX: number,
  localY: number,
  boxW: number,
  boxH: number,
  vidW: number,
  vidH: number,
  frameW: number,
  frameH: number,
  zoom: number,
  panX: number,
  panY: number
): { x: number; y: number } | null {
  if (boxW <= 0 || boxH <= 0 || vidW <= 0 || vidH <= 0 || frameW <= 0 || frameH <= 0) {
    return null;
  }
  const z = Math.max(1, Math.min(3.5, zoom));
  const cx = boxW / 2;
  const cy = boxH / 2;
  const ux = cx + (localX - panX - cx) / z;
  const uy = cy + (localY - panY - cy) / z;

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
  const nx = (ux - baseLeft) / drawW;
  const ny = (uy - baseTop) / drawH;
  return {
    x: Math.max(0, Math.min(frameW - 1, Math.round(nx * frameW))),
    y: Math.max(0, Math.min(frameH - 1, Math.round(ny * frameH))),
  };
}

export function computeTextDiff(
  prevVal: string,
  nextVal: string,
  sentinel: string
): { deleted: number; added: string; sendBackOnEmpty: boolean } {
  const cleanPrev = prevVal.startsWith(sentinel) ? prevVal.slice(sentinel.length) : prevVal;
  const cleanNext = nextVal.startsWith(sentinel) ? nextVal.slice(sentinel.length) : nextVal;

  if (nextVal.length === 0 && cleanPrev.length === 0) {
    return { deleted: 0, added: '', sendBackOnEmpty: true };
  }

  const max = Math.min(cleanPrev.length, cleanNext.length);
  let prefixLen = 0;
  while (prefixLen < max && cleanPrev[prefixLen] === cleanNext[prefixLen]) {
    prefixLen++;
  }
  return {
    deleted: cleanPrev.length - prefixLen,
    added: cleanNext.slice(prefixLen),
    sendBackOnEmpty: false,
  };
}

export function computePlayoutTargetsMs(
  smoothMode: 'smooth' | 'responsive',
  isWan: boolean,
  lipSyncMs: number
): { videoMs: number; audioMs: number | null } {
  const baseVideoMs =
    smoothMode === 'smooth'
      ? isWan
        ? 40
        : 20
      : isWan
        ? 15
        : 0;
  const baseAudioMs = isWan ? 40 : 20;
  const offset = Math.max(-100, Math.min(100, Math.round(Number.isFinite(lipSyncMs) ? lipSyncMs : 0)));
  if (offset === 0) {
    return { videoMs: baseVideoMs, audioMs: null };
  }
  if (offset > 0) {
    return { videoMs: baseVideoMs, audioMs: baseAudioMs + offset };
  }
  return { videoMs: baseVideoMs + Math.abs(offset), audioMs: null };
}

export function sanitizeTouchDelta(
  rawDx: number,
  rawDy: number,
  maxJumpPx = 120
): { dx: number; dy: number } {
  if (!Number.isFinite(rawDx) || !Number.isFinite(rawDy)) {
    return { dx: 0, dy: 0 };
  }
  if (Math.abs(rawDx) > maxJumpPx || Math.abs(rawDy) > maxJumpPx) {
    return { dx: 0, dy: 0 };
  }
  return { dx: rawDx, dy: rawDy };
}
