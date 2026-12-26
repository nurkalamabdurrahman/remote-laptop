export type HealthVerdict = 'ok' | 'request_keyframe' | 'reconnect';

/**
 * Pure connection health monitor that distinguishes temporary lag / Wi-Fi jitter
 * from a truly dead connection. Never tears down an active session just because a
 * single ping/pong was delayed or video momentarily paused.
 */
export class ConnectionHealthMonitor {
  public lastPongAt = 0;
  public lastActivityAt = 0;
  public lastVideoTime = -1;
  public videoStallSince = 0;
  public lastKeyframeReqAt = 0;
  public lastNetworkType = '';
  public consecutiveProbeFails = 0;

  constructor(initialNetworkType = '') {
    this.lastNetworkType = initialNetworkType;
  }

  public reset(networkType = this.lastNetworkType): void {
    this.lastPongAt = 0;
    this.lastActivityAt = 0;
    this.lastVideoTime = -1;
    this.videoStallSince = 0;
    this.lastKeyframeReqAt = 0;
    this.lastNetworkType = networkType;
    this.consecutiveProbeFails = 0;
  }

  public markConnected(now: number, videoTime = 0): void {
    this.lastPongAt = now;
    this.lastActivityAt = now;
    this.lastVideoTime = videoTime >= 0 ? videoTime : -1;
    this.videoStallSince = 0;
    this.lastKeyframeReqAt = 0;
    this.consecutiveProbeFails = 0;
  }

  public markActivity(now: number): void {
    if (now > this.lastActivityAt) {
      this.lastActivityAt = now;
    }
  }

  public markPong(now: number): void {
    if (now > this.lastPongAt) {
      this.lastPongAt = now;
    }
    this.markActivity(now);
    this.consecutiveProbeFails = 0;
  }

  public evaluateTick(
    now: number,
    videoTime: number,
    hidden: boolean,
    videoPaused: boolean
  ): HealthVerdict {
    if (hidden) {
      this.videoStallSince = 0;
      return 'ok';
    }

    if (!videoPaused && videoTime >= 0 && videoTime > this.lastVideoTime + 0.001) {
      this.lastVideoTime = videoTime;
      this.markActivity(now);
      this.videoStallSince = 0;
    }

    const lastAlive = Math.max(this.lastPongAt, this.lastActivityAt);
    if (this.lastActivityAt > 0 && now - lastAlive >= 18_000) {
      return 'reconnect';
    }

    if (!videoPaused && videoTime >= 0 && this.lastVideoTime >= 0) {
      if (videoTime <= this.lastVideoTime + 0.001) {
        if (this.videoStallSince === 0) {
          this.videoStallSince = now;
        } else if (
          now - this.videoStallSince >= 5_000 &&
          now - this.lastKeyframeReqAt >= 5_000
        ) {
          this.lastKeyframeReqAt = now;
          return 'request_keyframe';
        }
      }
    } else {
      this.videoStallSince = 0;
    }

    return 'ok';
  }

  public shouldProbeOnNetworkChange(nextType: string): boolean {
    if (nextType && nextType === this.lastNetworkType) {
      return false;
    }
    this.lastNetworkType = nextType;
    return true;
  }

  public recordNetProbeResult(ok: boolean, now: number): boolean {
    if (ok) {
      this.consecutiveProbeFails = 0;
      this.markActivity(now);
      return false;
    }
    this.consecutiveProbeFails += 1;
    const lastAlive = Math.max(this.lastPongAt, this.lastActivityAt);
    return this.consecutiveProbeFails >= 2 && now - lastAlive >= 6_000;
  }
}
