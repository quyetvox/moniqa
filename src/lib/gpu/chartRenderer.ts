import type { Float64RingBuffer } from "../utils/ringBuffer";

export interface GpuCapability {
  available: boolean;
  backend: "webgl2" | "canvas2d";
  renderer: string;
  vendor: string;
}

export type SeriesDataSource = Float64RingBuffer | readonly number[];

export interface RenderSeries {
  data: SeriesDataSource;
  limit: number;
  color: string;
  fillAlpha?: number;
  lineWidth?: number;
}

export interface GridLine {
  yPx: number;
  color: string;
  dashed?: boolean;
}

export interface ChartRenderParams {
  width: number;
  height: number;
  padLeft: number;
  padRight: number;
  padTop: number;
  padBottom: number;
  yMax: number;
  series: RenderSeries[];
  gridLines?: GridLine[];
  hoverX?: number | null;
  hoverColor?: string;
}

export interface SurfaceOptions {
  /**
   * Use the shared hardware WebGL2 GPU renderer when available (ideal for larger multi-series
   * LineCharts). Small sparklines (e.g. 48x22) set this to false to avoid GPU blit overhead
   * and stay ultra-lightweight on Canvas 2D.
   */
  preferGpu?: boolean;
}

type Rgba = [number, number, number, number];

const SOFTWARE_RENDERERS = [
  "swiftshader",
  "llvmpipe",
  "softpipe",
  "microsoft basic render driver",
  "software renderer",
  "mesa offscreen",
];

let cachedCapability: GpuCapability | null = null;

/**
 * Probes whether a hardware-accelerated WebGL2 GPU context is available.
 * Automatically rejects software rasterizers (SwiftShader/llvmpipe) and falls back to Canvas 2D.
 */
export function detectGpuCapability(): GpuCapability {
  if (cachedCapability) return cachedCapability;
  if (typeof document === "undefined") {
    cachedCapability = {
      available: false,
      backend: "canvas2d",
      renderer: "SSR / Headless",
      vendor: "CPU",
    };
    return cachedCapability;
  }

  try {
    const probe = document.createElement("canvas");
    probe.width = 1;
    probe.height = 1;
    const gl = probe.getContext("webgl2", {
      alpha: true,
      antialias: true,
      depth: false,
      stencil: false,
      preserveDrawingBuffer: false,
      failIfMajorPerformanceCaveat: true,
      powerPreference: "low-power",
    });

    if (!gl) {
      cachedCapability = {
        available: false,
        backend: "canvas2d",
        renderer: "WebGL2 unavailable",
        vendor: "CPU",
      };
      return cachedCapability;
    }

    let renderer = String(gl.getParameter(gl.RENDERER) ?? "Hardware GPU");
    let vendor = String(gl.getParameter(gl.VENDOR) ?? "GPU");
    const dbg = gl.getExtension("WEBGL_debug_renderer_info");
    if (dbg) {
      const unmaskedRenderer = gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL);
      const unmaskedVendor = gl.getParameter(dbg.UNMASKED_VENDOR_WEBGL);
      if (unmaskedRenderer) renderer = String(unmaskedRenderer);
      if (unmaskedVendor) vendor = String(unmaskedVendor);
    }

    const lower = renderer.toLowerCase();
    const isSoftware = SOFTWARE_RENDERERS.some((s) => lower.includes(s));

    gl.getExtension("WEBGL_lose_context")?.loseContext();

    if (isSoftware) {
      cachedCapability = {
        available: false,
        backend: "canvas2d",
        renderer: `${renderer} (software fallback)`,
        vendor,
      };
      return cachedCapability;
    }

    cachedCapability = {
      available: true,
      backend: "webgl2",
      renderer,
      vendor,
    };
    return cachedCapability;
  } catch {
    cachedCapability = {
      available: false,
      backend: "canvas2d",
      renderer: "Canvas 2D Fallback",
      vendor: "CPU",
    };
    return cachedCapability;
  }
}

function isRingBuffer(src: SeriesDataSource): src is Float64RingBuffer {
  return typeof (src as Float64RingBuffer).tailLength === "function";
}

export function getSeriesLength(src: SeriesDataSource, limit: number): number {
  return isRingBuffer(src) ? src.tailLength(limit) : Math.min(src.length, limit);
}

export function getSeriesValue(src: SeriesDataSource, limit: number, idx: number): number {
  if (isRingBuffer(src)) {
    return src.atTail(limit, idx);
  }
  const n = Math.min(src.length, limit);
  const start = src.length - n;
  return src[start + idx] ?? 0;
}

export function getSeriesPeak(src: SeriesDataSource, limit: number): number {
  if (isRingBuffer(src)) {
    return src.tailMax(limit);
  }
  const n = Math.min(src.length, limit);
  const start = src.length - n;
  let peak = 0;
  for (let i = 0; i < n; i++) {
    const v = src[start + i];
    if (v > peak) peak = v;
  }
  return peak;
}

const colorParseCache = new Map<string, Rgba>();

function parseColorString(raw: string): Rgba {
  const cached = colorParseCache.get(raw);
  if (cached) return cached;

  const s = raw.trim();
  let rgba: Rgba = [0.4, 0.65, 0.9, 1.0];

  if (s.startsWith("#")) {
    const hex = s.slice(1);
    if (hex.length === 3) {
      rgba = [
        parseInt(hex[0] + hex[0], 16) / 255,
        parseInt(hex[1] + hex[1], 16) / 255,
        parseInt(hex[2] + hex[2], 16) / 255,
        1.0,
      ];
    } else if (hex.length === 6 || hex.length === 8) {
      rgba = [
        parseInt(hex.slice(0, 2), 16) / 255,
        parseInt(hex.slice(2, 4), 16) / 255,
        parseInt(hex.slice(4, 6), 16) / 255,
        hex.length === 8 ? parseInt(hex.slice(6, 8), 16) / 255 : 1.0,
      ];
    }
  } else {
    const m = s.match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)/i);
    if (m) {
      rgba = [
        Number(m[1]) / 255,
        Number(m[2]) / 255,
        Number(m[3]) / 255,
        m[4] !== undefined ? Number(m[4]) : 1.0,
      ];
    }
  }

  colorParseCache.set(raw, rgba);
  return rgba;
}

function resolveColor(color: string, style: CSSStyleDeclaration | null): { css: string; rgba: Rgba } {
  let resolved = color.trim();
  if (resolved.startsWith("var(") && style) {
    const varName = resolved.slice(4, -1).split(",")[0].trim();
    const val = style.getPropertyValue(varName).trim();
    if (val) resolved = val;
  }
  return { css: resolved, rgba: parseColorString(resolved) };
}

const VERT_SRC = `#version 300 es
precision mediump float;
in vec2 a_pos;
uniform vec2 u_res;
void main() {
  vec2 clip = (a_pos / u_res) * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
}
`;

const FRAG_SRC = `#version 300 es
precision mediump float;
uniform vec4 u_color;
out vec4 outColor;
void main() {
  outColor = u_color;
}
`;

function compileShader(gl: WebGL2RenderingContext, type: number, src: string): WebGLShader | null {
  const shader = gl.createShader(type);
  if (!shader) return null;
  gl.shaderSource(shader, src);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    gl.deleteShader(shader);
    return null;
  }
  return shader;
}

/**
 * Singleton offscreen WebGL2 renderer shared by all GPU-accelerated charts in the window.
 * Keeps total GPU contexts at exactly 1 (saving ~80-150 MB VRAM/RAM compared to per-chart
 * WebGL2 contexts and preventing WebKit's 8-context eviction limit).
 */
class SharedWebGL2Engine {
  readonly canvas: HTMLCanvasElement;
  private gl: WebGL2RenderingContext | null = null;
  private program: WebGLProgram | null = null;
  private vbo: WebGLBuffer | null = null;
  private vao: WebGLVertexArrayObject | null = null;
  private uResLoc: WebGLUniformLocation | null = null;
  private uColorLoc: WebGLUniformLocation | null = null;
  private vboCapacityFloats = 0;

  private verts = new Float32Array(2048);
  private ptX = new Float32Array(512);
  private ptY = new Float32Array(512);
  private contextLost = false;

  constructor() {
    this.canvas = document.createElement("canvas");
    const gl = this.canvas.getContext("webgl2", {
      alpha: true,
      antialias: true,
      depth: false,
      stencil: false,
      preserveDrawingBuffer: false,
      powerPreference: "low-power",
    });
    if (gl && this.initWebGL(gl)) {
      this.gl = gl;
      this.canvas.addEventListener("webglcontextlost", this.onContextLost, false);
      this.canvas.addEventListener("webglcontextrestored", this.onContextRestored, false);
    }
  }

  get ready(): boolean {
    return this.gl !== null && !this.contextLost;
  }

  private onContextLost = (e: Event) => {
    e.preventDefault();
    this.contextLost = true;
  };

  private onContextRestored = () => {
    this.contextLost = false;
    if (this.gl) {
      this.initWebGL(this.gl);
    }
  };

  private initWebGL(gl: WebGL2RenderingContext): boolean {
    const vs = compileShader(gl, gl.VERTEX_SHADER, VERT_SRC);
    const fs = compileShader(gl, gl.FRAGMENT_SHADER, FRAG_SRC);
    if (!vs || !fs) return false;

    const program = gl.createProgram();
    if (!program) return false;
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    gl.linkProgram(program);
    gl.deleteShader(vs);
    gl.deleteShader(fs);

    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      gl.deleteProgram(program);
      return false;
    }

    const vao = gl.createVertexArray();
    const vbo = gl.createBuffer();
    if (!vao || !vbo) {
      gl.deleteProgram(program);
      return false;
    }

    const aPos = gl.getAttribLocation(program, "a_pos");
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
    gl.enableVertexAttribArray(aPos);
    gl.vertexAttribPointer(aPos, 2, gl.FLOAT, false, 0, 0);

    this.vboCapacityFloats = 2048;
    gl.bufferData(gl.ARRAY_BUFFER, this.vboCapacityFloats * 4, gl.DYNAMIC_DRAW);

    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);

    this.program = program;
    this.vao = vao;
    this.vbo = vbo;
    this.uResLoc = gl.getUniformLocation(program, "u_res");
    this.uColorLoc = gl.getUniformLocation(program, "u_color");
    return true;
  }

  private ensureBuffers(pointCount: number) {
    if (this.ptX.length < pointCount) {
      const next = Math.max(pointCount, this.ptX.length * 2);
      this.ptX = new Float32Array(next);
      this.ptY = new Float32Array(next);
    }
    const neededFloats = pointCount * 4 + 16;
    if (this.verts.length < neededFloats) {
      this.verts = new Float32Array(Math.max(neededFloats, this.verts.length * 2));
    }
  }

  private drawGlStrip(gl: WebGL2RenderingContext, floatCount: number, mode: number, rgba: Rgba) {
    if (floatCount <= 0) return;
    if (floatCount > this.vboCapacityFloats) {
      this.vboCapacityFloats = Math.max(floatCount, this.vboCapacityFloats * 2);
      gl.bufferData(gl.ARRAY_BUFFER, this.vboCapacityFloats * 4, gl.DYNAMIC_DRAW);
    }
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, this.verts.subarray(0, floatCount));
    gl.uniform4f(this.uColorLoc, rgba[0], rgba[1], rgba[2], rgba[3]);
    gl.drawArrays(mode, 0, floatCount / 2);
  }

  renderTo(
    targetCtx: CanvasRenderingContext2D,
    pw: number,
    ph: number,
    dpr: number,
    params: ChartRenderParams,
    style: CSSStyleDeclaration | null
  ): boolean {
    const gl = this.gl;
    if (!gl || this.contextLost) return false;

    if (this.canvas.width < pw) this.canvas.width = pw;
    if (this.canvas.height < ph) this.canvas.height = ph;

    // WebGL viewport origin is bottom-left; align to top-left of shared offscreen canvas.
    const yOffset = this.canvas.height - ph;
    gl.viewport(0, yOffset, pw, ph);
    gl.enable(gl.SCISSOR_TEST);
    gl.scissor(0, yOffset, pw, ph);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);

    gl.useProgram(this.program);
    gl.bindVertexArray(this.vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.vbo);
    gl.uniform2f(this.uResLoc, pw, ph);

    const padLeft = params.padLeft * dpr;
    const padRight = params.padRight * dpr;
    const padTop = params.padTop * dpr;
    const padBottom = params.padBottom * dpr;
    const plotW = Math.max(pw - padLeft - padRight, 1);
    const plotH = Math.max(ph - padTop - padBottom, 1);
    const bottomY = padTop + plotH;
    const yMax = params.yMax > 0 ? params.yMax : 1;

    if (params.gridLines && params.gridLines.length > 0) {
      for (const g of params.gridLines) {
        const y = Math.round(g.yPx * dpr) + 0.5;
        const { rgba } = resolveColor(g.color, style);
        if (g.dashed) {
          const dash = 3 * dpr;
          const gap = 3 * dpr;
          let count = 0;
          const segs = Math.ceil(plotW / (dash + gap));
          this.ensureBuffers(segs + 2);
          for (let x = padLeft; x < padLeft + plotW; x += dash + gap) {
            const x2 = Math.min(x + dash, padLeft + plotW);
            this.verts[count++] = x;
            this.verts[count++] = y;
            this.verts[count++] = x2;
            this.verts[count++] = y;
          }
          this.drawGlStrip(gl, count, gl.LINES, rgba);
        } else {
          this.verts[0] = padLeft;
          this.verts[1] = y;
          this.verts[2] = padLeft + plotW;
          this.verts[3] = y;
          this.drawGlStrip(gl, 4, gl.LINES, rgba);
        }
      }
    }

    for (const s of params.series) {
      const n = getSeriesLength(s.data, s.limit);
      if (n === 0) continue;

      const pts = n === 1 ? 2 : n;
      this.ensureBuffers(pts);

      if (n === 1) {
        const v = Math.max(0, Math.min(getSeriesValue(s.data, s.limit, 0), yMax));
        const y = bottomY - (v / yMax) * plotH;
        this.ptX[0] = padLeft;
        this.ptY[0] = y;
        this.ptX[1] = padLeft + plotW;
        this.ptY[1] = y;
      } else {
        const stepX = plotW / (n - 1);
        const invYMax = plotH / yMax;
        for (let i = 0; i < n; i++) {
          const v = getSeriesValue(s.data, s.limit, i);
          const clamped = v < 0 ? 0 : v > yMax ? yMax : v;
          this.ptX[i] = padLeft + i * stepX;
          this.ptY[i] = bottomY - clamped * invYMax;
        }
      }

      const { rgba } = resolveColor(s.color, style);
      const fillAlpha = s.fillAlpha ?? 0.12;

      if (fillAlpha > 0) {
        let k = 0;
        for (let i = 0; i < pts; i++) {
          this.verts[k++] = this.ptX[i];
          this.verts[k++] = this.ptY[i];
          this.verts[k++] = this.ptX[i];
          this.verts[k++] = bottomY;
        }
        this.drawGlStrip(gl, k, gl.TRIANGLE_STRIP, [rgba[0], rgba[1], rgba[2], rgba[3] * fillAlpha]);
      }

      const halfW = (s.lineWidth ?? 1.5) * dpr * 0.5;
      let k = 0;
      for (let i = 0; i < pts; i++) {
        const x = this.ptX[i];
        const y = this.ptY[i];
        const dx =
          i === 0
            ? this.ptX[1] - x
            : i === pts - 1
              ? x - this.ptX[i - 1]
              : this.ptX[i + 1] - this.ptX[i - 1];
        const dy =
          i === 0
            ? this.ptY[1] - y
            : i === pts - 1
              ? y - this.ptY[i - 1]
              : this.ptY[i + 1] - this.ptY[i - 1];
        const len = Math.hypot(dx, dy) || 1;
        const nx = (-dy / len) * halfW;
        const ny = (dx / len) * halfW;
        this.verts[k++] = x + nx;
        this.verts[k++] = y + ny;
        this.verts[k++] = x - nx;
        this.verts[k++] = y - ny;
      }
      this.drawGlStrip(gl, k, gl.TRIANGLE_STRIP, rgba);
    }

    if (params.hoverX != null) {
      const hx = Math.round(params.hoverX * dpr) + 0.5;
      const { rgba } = resolveColor(params.hoverColor ?? "var(--text-3)", style);
      const dash = 3 * dpr;
      const gap = 2 * dpr;
      const segs = Math.ceil(plotH / (dash + gap));
      this.ensureBuffers(segs + 2);
      let k = 0;
      for (let y = padTop; y < bottomY; y += dash + gap) {
        this.verts[k++] = hx;
        this.verts[k++] = y;
        this.verts[k++] = hx;
        this.verts[k++] = Math.min(y + dash, bottomY);
      }
      this.drawGlStrip(gl, k, gl.LINES, rgba);
    }

    gl.disable(gl.SCISSOR_TEST);

    // Blit the GPU-rendered frame onto the chart's lightweight 2D canvas.
    targetCtx.setTransform(1, 0, 0, 1, 0, 0);
    targetCtx.clearRect(0, 0, pw, ph);
    targetCtx.drawImage(this.canvas, 0, 0, pw, ph, 0, 0, pw, ph);
    return true;
  }

  destroy() {
    this.canvas.removeEventListener("webglcontextlost", this.onContextLost);
    this.canvas.removeEventListener("webglcontextrestored", this.onContextRestored);
    if (this.gl) {
      if (this.vbo) this.gl.deleteBuffer(this.vbo);
      if (this.vao) this.gl.deleteVertexArray(this.vao);
      if (this.program) this.gl.deleteProgram(this.program);
      this.gl.getExtension("WEBGL_lose_context")?.loseContext();
      this.gl = null;
    }
  }
}

let sharedEngine: SharedWebGL2Engine | null = null;
let sharedRefCount = 0;

function acquireSharedGpu(): SharedWebGL2Engine | null {
  if (!detectGpuCapability().available) return null;
  if (!sharedEngine) {
    sharedEngine = new SharedWebGL2Engine();
    if (!sharedEngine.ready) {
      sharedEngine.destroy();
      sharedEngine = null;
      return null;
    }
  }
  sharedRefCount += 1;
  return sharedEngine;
}

function releaseSharedGpu() {
  sharedRefCount = Math.max(0, sharedRefCount - 1);
  if (sharedRefCount === 0 && sharedEngine) {
    sharedEngine.destroy();
    sharedEngine = null;
  }
}

/**
 * Lightweight chart surface: uses a single shared WebGL2 GPU engine for large charts
 * (1 GPU context total across the entire app) and Canvas 2D for tiny sparklines or
 * machines without hardware GPU.
 */
export class GpuChartSurface {
  private readonly canvas: HTMLCanvasElement;
  private ctx2d: CanvasRenderingContext2D | null;
  private gpuEngine: SharedWebGL2Engine | null = null;
  private dpr = 1;
  private cssW = 0;
  private cssH = 0;

  readonly backend: "webgl2" | "canvas2d";

  constructor(canvas: HTMLCanvasElement, options: SurfaceOptions = {}) {
    this.canvas = canvas;
    this.ctx2d = canvas.getContext("2d", { alpha: true });

    if (options.preferGpu !== false) {
      this.gpuEngine = acquireSharedGpu();
    }
    this.backend = this.gpuEngine ? "webgl2" : "canvas2d";
  }

  private syncSize(width: number, height: number) {
    const dpr = typeof window !== "undefined" ? Math.min(window.devicePixelRatio || 1, 2) : 1;
    if (this.cssW === width && this.cssH === height && this.dpr === dpr) return;
    this.cssW = width;
    this.cssH = height;
    this.dpr = dpr;
    this.canvas.width = Math.max(1, Math.round(width * dpr));
    this.canvas.height = Math.max(1, Math.round(height * dpr));
  }

  render(params: ChartRenderParams): void {
    const { width, height } = params;
    if (width <= 0 || height <= 0 || !this.ctx2d) return;

    this.syncSize(width, height);
    const style = typeof window !== "undefined" ? getComputedStyle(this.canvas) : null;

    if (
      this.gpuEngine &&
      this.gpuEngine.renderTo(
        this.ctx2d,
        this.canvas.width,
        this.canvas.height,
        this.dpr,
        params,
        style
      )
    ) {
      return;
    }

    this.renderCanvas2D(params, style);
  }

  private renderCanvas2D(params: ChartRenderParams, style: CSSStyleDeclaration | null): void {
    const ctx = this.ctx2d!;
    const dpr = this.dpr;
    const { width, height, padLeft, padRight, padTop, padBottom } = params;
    const plotW = Math.max(width - padLeft - padRight, 1);
    const plotH = Math.max(height - padTop - padBottom, 1);
    const bottomY = padTop + plotH;
    const yMax = params.yMax > 0 ? params.yMax : 1;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, width, height);

    if (params.gridLines) {
      for (const g of params.gridLines) {
        const { css } = resolveColor(g.color, style);
        ctx.save();
        ctx.strokeStyle = css;
        ctx.lineWidth = 1;
        if (g.dashed) ctx.setLineDash([2, 2]);
        ctx.beginPath();
        ctx.moveTo(padLeft, g.yPx + 0.5);
        ctx.lineTo(padLeft + plotW, g.yPx + 0.5);
        ctx.stroke();
        ctx.restore();
      }
    }

    for (const s of params.series) {
      const n = getSeriesLength(s.data, s.limit);
      if (n === 0) continue;

      const { css, rgba } = resolveColor(s.color, style);
      const stepX = n > 1 ? plotW / (n - 1) : plotW;
      const invYMax = plotH / yMax;

      ctx.beginPath();
      if (n === 1) {
        const v = Math.max(0, Math.min(getSeriesValue(s.data, s.limit, 0), yMax));
        const y = bottomY - v * invYMax;
        ctx.moveTo(padLeft, y);
        ctx.lineTo(padLeft + plotW, y);
      } else {
        for (let i = 0; i < n; i++) {
          const v = getSeriesValue(s.data, s.limit, i);
          const clamped = v < 0 ? 0 : v > yMax ? yMax : v;
          const x = padLeft + i * stepX;
          const y = bottomY - clamped * invYMax;
          if (i === 0) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
      }

      ctx.strokeStyle = css;
      ctx.lineWidth = s.lineWidth ?? 1.5;
      ctx.lineJoin = "round";
      ctx.lineCap = "round";
      ctx.stroke();

      const fillAlpha = s.fillAlpha ?? 0.12;
      if (fillAlpha > 0) {
        ctx.lineTo(padLeft + plotW, bottomY);
        ctx.lineTo(padLeft, bottomY);
        ctx.closePath();
        ctx.fillStyle = `rgba(${Math.round(rgba[0] * 255)}, ${Math.round(rgba[1] * 255)}, ${Math.round(rgba[2] * 255)}, ${(rgba[3] * fillAlpha).toFixed(3)})`;
        ctx.fill();
      }
    }

    if (params.hoverX != null) {
      const { css } = resolveColor(params.hoverColor ?? "var(--text-3)", style);
      ctx.save();
      ctx.strokeStyle = css;
      ctx.lineWidth = 1;
      ctx.setLineDash([3, 2]);
      ctx.beginPath();
      ctx.moveTo(params.hoverX + 0.5, padTop);
      ctx.lineTo(params.hoverX + 0.5, bottomY);
      ctx.stroke();
      ctx.restore();
    }
  }

  destroy(): void {
    if (this.gpuEngine) {
      releaseSharedGpu();
      this.gpuEngine = null;
    }
    this.ctx2d = null;
  }
}
