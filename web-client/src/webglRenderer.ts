export type SharpnessMode = 'off' | 'soft' | 'crisp';

const VERT_SHADER_GL2 = `#version 300 es
in vec2 a_pos;
out vec2 v_uv;
void main() {
  v_uv = a_pos * 0.5 + 0.5;
  v_uv.y = 1.0 - v_uv.y;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}`;

const FRAG_SHADER_GL2 = `#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_texelSize;
uniform float u_sharpness;
uniform float u_vibrance;
in vec2 v_uv;
out vec4 fragColor;

vec3 applyVibrance(vec3 color, float amount) {
  float luma = dot(color, vec3(0.2126, 0.7152, 0.0722));
  float maxC = max(color.r, max(color.g, color.b));
  float minC = min(color.r, min(color.g, color.b));
  float boost = amount * (1.0 - (maxC - minC));
  return clamp(mix(vec3(luma), color, 1.0 + boost), 0.0, 1.0);
}

void main() {
  vec3 c = texture(u_tex, v_uv).rgb;
  if (u_sharpness > 0.001) {
    vec3 n = texture(u_tex, v_uv + vec2(0.0, -u_texelSize.y)).rgb;
    vec3 s = texture(u_tex, v_uv + vec2(0.0, u_texelSize.y)).rgb;
    vec3 e = texture(u_tex, v_uv + vec2(u_texelSize.x, 0.0)).rgb;
    vec3 w = texture(u_tex, v_uv + vec2(-u_texelSize.x, 0.0)).rgb;

    // Lightweight 5-tap AMD FidelityFX CAS filter
    vec3 minRGB = min(min(min(n, s), min(e, w)), c);
    vec3 maxRGB = max(max(max(n, s), max(e, w)), c);
    vec3 amp = clamp(min(minRGB, 1.0 - maxRGB) / max(maxRGB, vec3(0.0001)), 0.0, 1.0);
    amp = sqrt(amp);
    float peak = mix(-0.125, -0.22, clamp(u_sharpness, 0.0, 1.0));
    vec3 weight = amp * peak;
    vec3 rcp = 1.0 / (1.0 + 4.0 * weight);
    c = clamp((c + (n + s + e + w) * weight) * rcp, 0.0, 1.0);
  }
  if (u_vibrance > 0.001) {
    c = applyVibrance(c, u_vibrance);
  }
  fragColor = vec4(c, 1.0);
}`;

const VERT_SHADER_GL1 = `
attribute vec2 a_pos;
varying vec2 v_uv;
void main() {
  v_uv = a_pos * 0.5 + 0.5;
  v_uv.y = 1.0 - v_uv.y;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}`;

const FRAG_SHADER_GL1 = `
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_texelSize;
uniform float u_sharpness;
uniform float u_vibrance;
varying vec2 v_uv;

vec3 applyVibrance(vec3 color, float amount) {
  float luma = dot(color, vec3(0.2126, 0.7152, 0.0722));
  float maxC = max(color.r, max(color.g, color.b));
  float minC = min(color.r, min(color.g, color.b));
  float boost = amount * (1.0 - (maxC - minC));
  return clamp(mix(vec3(luma), color, 1.0 + boost), 0.0, 1.0);
}

void main() {
  vec3 c = texture2D(u_tex, v_uv).rgb;
  if (u_sharpness > 0.001) {
    vec3 n = texture2D(u_tex, v_uv + vec2(0.0, -u_texelSize.y)).rgb;
    vec3 s = texture2D(u_tex, v_uv + vec2(0.0, u_texelSize.y)).rgb;
    vec3 e = texture2D(u_tex, v_uv + vec2(u_texelSize.x, 0.0)).rgb;
    vec3 w = texture2D(u_tex, v_uv + vec2(-u_texelSize.x, 0.0)).rgb;

    vec3 minRGB = min(min(min(n, s), min(e, w)), c);
    vec3 maxRGB = max(max(max(n, s), max(e, w)), c);
    vec3 amp = clamp(min(minRGB, 1.0 - maxRGB) / max(maxRGB, vec3(0.0001)), 0.0, 1.0);
    amp = sqrt(amp);
    float peak = mix(-0.125, -0.22, clamp(u_sharpness, 0.0, 1.0));
    vec3 weight = amp * peak;
    vec3 rcp = 1.0 / (1.0 + 4.0 * weight);
    c = clamp((c + (n + s + e + w) * weight) * rcp, 0.0, 1.0);
  }
  if (u_vibrance > 0.001) {
    c = applyVibrance(c, u_vibrance);
  }
  gl_FragColor = vec4(c, 1.0);
}`;

function compileShader(
  gl: WebGLRenderingContext | WebGL2RenderingContext,
  type: number,
  src: string
): WebGLShader | null {
  const sh = gl.createShader(type);
  if (!sh) return null;
  gl.shaderSource(sh, src);
  gl.compileShader(sh);
  if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
    gl.deleteShader(sh);
    return null;
  }
  return sh;
}

export class WebGLVideoRenderer {
  private canvas: HTMLCanvasElement;
  private videoEl: HTMLVideoElement | null = null;
  private gl: WebGLRenderingContext | WebGL2RenderingContext | null = null;
  private program: WebGLProgram | null = null;
  private tex: WebGLTexture | null = null;
  private vbo: WebGLBuffer | null = null;
  private uTexelSize: WebGLUniformLocation | null = null;
  private uSharpness: WebGLUniformLocation | null = null;
  private uVibrance: WebGLUniformLocation | null = null;
  private mode: SharpnessMode = 'off';
  private vibrance = false;
  private paused = false;
  private rtcVisible = false;
  private contextLost = false;
  private destroyed = false;
  private supported = true;
  private rvfcId: number | null = null;
  private rafId: number | null = null;
  private lastVideoTime = -1;
  private onVideoFrame?: (w: number, h: number) => void;
  private onModeChange?: (active: boolean) => void;

  constructor(canvas: HTMLCanvasElement, onModeChange?: (active: boolean) => void) {
    this.canvas = canvas;
    this.onModeChange = onModeChange;
    this.canvas.addEventListener('webglcontextlost', this.handleContextLost, false);
    this.canvas.addEventListener('webglcontextrestored', this.handleContextRestored, false);
  }

  private ensureContext(): boolean {
    if (this.gl) return true;
    if (this.contextLost || !this.supported || this.destroyed) return false;
    this.initContext();
    if (!this.gl) {
      this.supported = false;
      return false;
    }
    return true;
  }

  private handleContextLost = (e: Event): void => {
    e.preventDefault();
    this.contextLost = true;
    this.gl = null;
    this.program = null;
    this.tex = null;
    this.vbo = null;
    this.syncVisibility();
  };

  private handleContextRestored = (): void => {
    if (this.destroyed) return;
    this.contextLost = false;
    this.supported = true;
    this.syncVisibility();
    if (this.isActive()) {
      this.renderOnce();
    }
  };

  private initContext(): void {
    const attrs: WebGLContextAttributes = {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      preserveDrawingBuffer: false,
      powerPreference: 'default',
    };
    const gl2 = this.canvas.getContext('webgl2', attrs) as WebGL2RenderingContext | null;
    const gl = gl2 ?? (this.canvas.getContext('webgl', attrs) as WebGLRenderingContext | null);
    if (!gl) return;

    const vs = compileShader(gl, gl.VERTEX_SHADER, gl2 ? VERT_SHADER_GL2 : VERT_SHADER_GL1);
    const fs = compileShader(gl, gl.FRAGMENT_SHADER, gl2 ? FRAG_SHADER_GL2 : FRAG_SHADER_GL1);
    if (!vs || !fs) {
      if (vs) gl.deleteShader(vs);
      if (fs) gl.deleteShader(fs);
      return;
    }

    const prog = gl.createProgram();
    if (!prog) return;
    gl.attachShader(prog, vs);
    gl.attachShader(prog, fs);
    gl.linkProgram(prog);
    gl.deleteShader(vs);
    gl.deleteShader(fs);
    if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
      gl.deleteProgram(prog);
      return;
    }

    const vbo = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const loc = gl.getAttribLocation(prog, 'a_pos');
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);

    const tex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);

    gl.useProgram(prog);
    const uTex = gl.getUniformLocation(prog, 'u_tex');
    gl.uniform1i(uTex, 0);
    this.uTexelSize = gl.getUniformLocation(prog, 'u_texelSize');
    this.uSharpness = gl.getUniformLocation(prog, 'u_sharpness');
    this.uVibrance = gl.getUniformLocation(prog, 'u_vibrance');

    this.gl = gl;
    this.program = prog;
    this.vbo = vbo;
    this.tex = tex;
    this.supported = true;
  }

  public isActive(): boolean {
    return (
      this.gl !== null &&
      this.supported &&
      !this.contextLost &&
      this.rtcVisible &&
      (this.mode !== 'off' || this.vibrance)
    );
  }

  public setRtcVisible(visible: boolean): void {
    this.rtcVisible = visible;
    this.syncVisibility();
    if (visible && this.isActive()) {
      this.renderOnce();
    }
  }

  public setMode(mode: SharpnessMode): void {
    this.mode = mode;
    this.syncVisibility();
    if (this.isActive()) {
      this.renderOnce();
    }
  }

  public setVibrance(enabled: boolean): void {
    this.vibrance = enabled;
    this.syncVisibility();
    if (this.isActive()) {
      this.renderOnce();
    }
  }

  public setPaused(paused: boolean): void {
    this.paused = paused;
  }

  private syncVisibility(): void {
    const want =
      this.supported &&
      !this.contextLost &&
      this.rtcVisible &&
      (this.mode !== 'off' || this.vibrance);
    const active = want && this.ensureContext();
    // Keep underlying <video> at full size behind opaque #screen-gl so Chrome Android
    // never throttles hardware decoding as an occluded/2x2px element.
    this.canvas.style.display = active ? 'block' : 'none';
    if (active) {
      if (this.videoEl && this.rvfcId === null && this.rafId === null) {
        this.startLoops();
      }
    } else {
      this.stopLoops();
    }
    this.onModeChange?.(active);
  }

  public attach(
    videoEl: HTMLVideoElement,
    onVideoFrame?: (width: number, height: number) => void
  ): void {
    this.stopLoops();
    this.videoEl = videoEl;
    this.onVideoFrame = onVideoFrame;
    this.syncVisibility();
  }

  private startLoops(): void {
    const videoEl = this.videoEl;
    if (!videoEl || this.destroyed || this.rvfcId !== null || this.rafId !== null) return;

    const v = videoEl as HTMLVideoElement & {
      requestVideoFrameCallback?: (cb: () => void) => number;
    };

    if (typeof v.requestVideoFrameCallback === 'function') {
      const tick = () => {
        if (this.destroyed || this.videoEl !== videoEl) return;
        const w = videoEl.videoWidth || 0;
        const h = videoEl.videoHeight || 0;
        if (w > 0 && h > 0) {
          this.onVideoFrame?.(w, h);
          if (this.isActive() && !this.paused) {
            this.renderOnce();
          }
        }
        this.rvfcId = v.requestVideoFrameCallback!(tick);
      };
      this.rvfcId = v.requestVideoFrameCallback(tick);
    } else {
      const tick = () => {
        if (this.destroyed || this.videoEl !== videoEl) return;
        const w = videoEl.videoWidth || 0;
        const h = videoEl.videoHeight || 0;
        if (w > 0 && h > 0 && videoEl.readyState >= 2 && videoEl.currentTime !== this.lastVideoTime) {
          this.lastVideoTime = videoEl.currentTime;
          this.onVideoFrame?.(w, h);
          if (this.isActive() && !this.paused) {
            this.renderOnce();
          }
        }
        this.rafId = requestAnimationFrame(tick);
      };
      this.rafId = requestAnimationFrame(tick);
    }
  }

  private renderOnce(): void {
    if (!this.ensureContext()) return;
    const gl = this.gl;
    const video = this.videoEl;
    if (!gl || !this.program || !this.tex || !video) return;
    if (video.readyState < 2 || video.videoWidth <= 0 || video.videoHeight <= 0) return;

    const vw = video.videoWidth;
    const vh = video.videoHeight;
    // Match native video dimensions (no upscaling to 1080p) to keep mobile GPU cool & touch responsive.
    if (this.canvas.width !== vw || this.canvas.height !== vh) {
      this.canvas.width = vw;
      this.canvas.height = vh;
      gl.viewport(0, 0, vw, vh);
    }

    const sharpness = this.mode === 'crisp' ? 0.85 : this.mode === 'soft' ? 0.45 : 0.0;
    const vib = this.vibrance ? 0.24 : 0.0;
    gl.useProgram(this.program);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.tex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, video);
    gl.uniform2f(this.uTexelSize, 1 / vw, 1 / vh);
    gl.uniform1f(this.uSharpness, sharpness);
    gl.uniform1f(this.uVibrance, vib);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  private stopLoops(): void {
    if (this.rvfcId !== null && this.videoEl) {
      const v = this.videoEl as HTMLVideoElement & {
        cancelVideoFrameCallback?: (id: number) => void;
      };
      if (typeof v.cancelVideoFrameCallback === 'function') {
        try {
          v.cancelVideoFrameCallback(this.rvfcId);
        } catch {}
      }
      this.rvfcId = null;
    }
    if (this.rafId !== null) {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
  }

  public destroy(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    this.stopLoops();
    this.canvas.removeEventListener('webglcontextlost', this.handleContextLost);
    this.canvas.removeEventListener('webglcontextrestored', this.handleContextRestored);
    if (this.gl) {
      if (this.tex) this.gl.deleteTexture(this.tex);
      if (this.vbo) this.gl.deleteBuffer(this.vbo);
      if (this.program) this.gl.deleteProgram(this.program);
    }
    this.gl = null;
    this.tex = null;
    this.vbo = null;
    this.program = null;
    this.videoEl = null;
  }
}
