// Zero-dependency WebGPU (primary) and WebGL2 (fallback) hardware presenter for emuforge
// WebAssembly cores (MPL-2.0). Consumes zero-copy binary GPU command packets emitted via
// `Session.gpuPacket()` without requiring `wasm-bindgen` or Wasm host imports.
//
// Format registry:
// - "VEC1": built-in resolution-independent CRT vector beam list (decay, MAX-blended SDF capsules,
//   optional 2-pass Gaussian CRT bloom, and physically based translucent overlay compositing).
// - Per-console plugins (`<id>-gpu.mjs`, e.g. `ps1emu-gpu.mjs`, `dsemu-gpu.mjs`, `n64emu-gpu.mjs`)
//   register their own 4-character packet formats via `registerGpuRenderer(format, factories)`.

const RENDERER_REGISTRY = new Map();

/**
 * Registers WebGPU and/or WebGL2 renderer factories for a 4-character GPU packet format
 * (such as `"VEC1"`, `"PS1G"`, `"DS3D"`, or `"N64R"`).
 */
export function registerGpuRenderer(format, factories) {
  const tag = String(format);
  if (tag.length !== 4) {
    throw new Error(`GPU packet format "${tag}" must be 4 ASCII characters`);
  }
  const prev = RENDERER_REGISTRY.get(tag) || {};
  RENDERER_REGISTRY.set(tag, {
    webgpu: factories?.webgpu || prev.webgpu || null,
    webgl2: factories?.webgl2 || prev.webgl2 || null,
  });
}

/**
 * Returns the 4-character GPU packet format tags registered for `backend` (`"webgpu"` or `"webgl2"`).
 */
export function registeredGpuFormats(backend) {
  const out = [];
  for (const [tag, factories] of RENDERER_REGISTRY.entries()) {
    if (!backend || factories[backend]) {
      out.push(tag);
    }
  }
  return out;
}

export const VEC1_HEADER_BYTES = 48;
export const VEC1_SEGMENT_BYTES = 32;
export const VEC1_FLAG_CLEAR_PERSISTENCE = 1 << 0;

/**
 * Parses the 48-byte header of a `"VEC1"` binary GPU packet (useful for tests and inspection).
 */
export function parseVec1Header(bytes) {
  const view = bytes instanceof DataView
    ? bytes
    : new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (view.byteLength < VEC1_HEADER_BYTES) {
    throw new Error(`VEC1 packet too short (${view.byteLength} bytes)`);
  }
  const magic = String.fromCharCode(
    view.getUint8(0),
    view.getUint8(1),
    view.getUint8(2),
    view.getUint8(3),
  );
  if (magic !== "VEC1") {
    throw new Error(`unexpected packet magic "${magic}" (expected "VEC1")`);
  }
  const version = view.getUint32(4, true);
  const flags = view.getUint32(8, true);
  const segmentCount = view.getUint32(12, true);
  const maxCoord = view.getFloat32(16, true);
  const persistence = view.getFloat32(20, true);
  const brightnessScale = view.getFloat32(24, true);
  const lineRadius = view.getFloat32(28, true);
  const bloomLevel = view.getFloat32(32, true);
  const phosphor = [
    view.getFloat32(36, true),
    view.getFloat32(40, true),
    view.getFloat32(44, true),
  ];
  const expected = VEC1_HEADER_BYTES + segmentCount * VEC1_SEGMENT_BYTES;
  if (view.byteLength < expected) {
    throw new Error(`VEC1 packet truncated (${view.byteLength} < ${expected})`);
  }
  return {
    magic,
    version,
    flags,
    clearPersistence: (flags & VEC1_FLAG_CLEAR_PERSISTENCE) !== 0,
    segmentCount,
    maxCoord,
    persistence,
    brightnessScale,
    lineRadius,
    bloomLevel,
    phosphor,
  };
}

/**
 * Decodes a Vectrex `.ovr` file (540 pixels wide, little-endian ABGR4444) into RGBA8888 pixels.
 */
export function decodeOvrOverlay(bytes) {
  const src = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  const width = 540;
  const rowBytes = width * 2;
  const height = Math.floor(src.byteLength / rowBytes);
  if (height === 0) {
    throw new Error("OVR overlay file is too small");
  }
  const rgba = new Uint8Array(width * height * 4);
  const view = new DataView(src.buffer, src.byteOffset, src.byteLength);
  for (let i = 0; i < width * height; i++) {
    const px = view.getUint16(i * 2, true);
    const a = ((px >>> 12) & 0xf) * 17;
    const b = ((px >>> 8) & 0xf) * 17;
    const g = ((px >>> 4) & 0xf) * 17;
    const r = (px & 0xf) * 17;
    const o = i * 4;
    rgba[o] = r;
    rgba[o + 1] = g;
    rgba[o + 2] = b;
    rgba[o + 3] = a;
  }
  return { width, height, rgba };
}

/**
 * Loads a browser overlay image from a `File`, `Blob`, `Uint8Array`, or URL (`.svg`, `.png`,
 * `.webp`, `.jpg`, or Vectrex `.ovr`) into `{ width, height, rgba }` at the requested target size
 * (keeping `.svg` overlays 1:1 razor-sharp at any resolution).
 */
export async function decodeOverlayFile(fileOrBytes, name = "", targetWidth = 960, targetHeight = 1280) {
  const lower = String(name || fileOrBytes?.name || "").toLowerCase();
  const raw = fileOrBytes instanceof Blob
    ? new Uint8Array(await fileOrBytes.arrayBuffer())
    : fileOrBytes instanceof Uint8Array
      ? fileOrBytes
      : new Uint8Array(fileOrBytes);

  if (lower.endsWith(".ovr")) {
    return decodeOvrOverlay(raw);
  }

  const isSvg = lower.endsWith(".svg") || looksLikeSvg(raw);
  const mime = isSvg ? "image/svg+xml" : (fileOrBytes?.type || "image/png");
  const blob = new Blob([raw], { type: mime });
  const url = URL.createObjectURL(blob);
  try {
    const img = new Image();
    img.decoding = "async";
    await new Promise((resolve, reject) => {
      img.onload = resolve;
      img.onerror = () => reject(new Error(`failed to decode overlay "${name || "image"}"`));
      img.src = url;
    });
    const w = isSvg ? Math.max(64, targetWidth | 0) : Math.max(1, img.naturalWidth || targetWidth);
    const h = isSvg ? Math.max(64, targetHeight | 0) : Math.max(1, img.naturalHeight || targetHeight);
    const off = typeof OffscreenCanvas !== "undefined"
      ? new OffscreenCanvas(w, h)
      : Object.assign(document.createElement("canvas"), { width: w, height: h });
    const ctx = off.getContext("2d");
    ctx.clearRect(0, 0, w, h);
    ctx.drawImage(img, 0, 0, w, h);
    const data = ctx.getImageData(0, 0, w, h);
    return { width: w, height: h, rgba: new Uint8Array(data.data.buffer) };
  } finally {
    URL.revokeObjectURL(url);
  }
}

function looksLikeSvg(bytes) {
  const head = new TextDecoder().decode(bytes.subarray(0, Math.min(bytes.length, 512)));
  return head.includes("<svg");
}

function nextPow2(n) {
  let v = Math.max(1, n | 0);
  v--;
  v |= v >> 1;
  v |= v >> 2;
  v |= v >> 4;
  v |= v >> 8;
  v |= v >> 16;
  return v + 1;
}

// ---------------------------------------------------------------------------
// WebGPU WGSL shaders for VEC1
// ---------------------------------------------------------------------------

const WGSL_DECAY = /* wgsl */ `
struct DecayParams {
  persistence: f32,
  _pad0: f32,
  _pad1: f32,
  _pad2: f32,
};
@group(0) @binding(0) var<uniform> u_decay: DecayParams;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(i32(vid & 2u) * 2 - 1);
  return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
  return vec4<f32>(u_decay.persistence, 0.0, 0.0, 1.0);
}
`;

const WGSL_BEAM = /* wgsl */ `
struct GpuSegment {
  coords: vec4<f32>,
  params: vec4<f32>,
};

struct BeamParams {
  resolution: vec2<f32>,
  inv_max_coord: f32,
  line_radius: f32,
  brightness_scale: f32,
  _pad0: f32,
  _pad1: f32,
  _pad2: f32,
};

@group(0) @binding(0) var<storage, read> segments: array<GpuSegment>;
@group(0) @binding(1) var<uniform> u_beam: BeamParams;

struct VsOut {
  @builtin(position) clip: vec4<f32>,
  @location(0) pos: vec2<f32>,
  @location(1) @interpolate(flat) a: vec2<f32>,
  @location(2) @interpolate(flat) b: vec2<f32>,
  @location(3) @interpolate(flat) bright: f32,
  @location(4) @interpolate(flat) radius: f32,
};

@vertex
fn vs_main(
  @builtin(vertex_index) vid: u32,
  @builtin(instance_index) iid: u32,
) -> VsOut {
  let seg = segments[iid];
  let half_res = u_beam.resolution * 0.5;
  let a = vec2<f32>(
    half_res.x * (1.0 + seg.coords.x * u_beam.inv_max_coord),
    half_res.y * (1.0 - seg.coords.y * u_beam.inv_max_coord),
  );
  let b = vec2<f32>(
    half_res.x * (1.0 + seg.coords.z * u_beam.inv_max_coord),
    half_res.y * (1.0 - seg.coords.w * u_beam.inv_max_coord),
  );

  let delta = b - a;
  let len = length(delta);
  let dir = select(vec2<f32>(1.0, 0.0), delta / len, len > 1e-4);
  let perp = vec2<f32>(-dir.y, dir.x);
  let pad = u_beam.line_radius + 1.5;

  var corners = array<vec2<f32>, 6>(
    vec2<f32>(0.0, -1.0),
    vec2<f32>(1.0, -1.0),
    vec2<f32>(1.0,  1.0),
    vec2<f32>(0.0, -1.0),
    vec2<f32>(1.0,  1.0),
    vec2<f32>(0.0,  1.0),
  );
  let c = corners[vid];
  let end_pt = mix(a, b, c.x);
  let end_sign = select(1.0, -1.0, c.x < 0.5);
  let px = end_pt + dir * (end_sign * pad) + perp * (c.y * pad);

  let ndc = vec2<f32>(
    (px.x / u_beam.resolution.x) * 2.0 - 1.0,
    1.0 - (px.y / u_beam.resolution.y) * 2.0,
  );

  var out: VsOut;
  out.clip = vec4<f32>(ndc, 0.0, 1.0);
  out.pos = px;
  out.a = a;
  out.b = b;
  out.bright = min(seg.params.x * u_beam.brightness_scale, 2.0);
  out.radius = u_beam.line_radius;
  return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
  let ab = in.b - in.a;
  let len2 = dot(ab, ab);
  let t = select(0.0, clamp(dot(in.pos - in.a, ab) / len2, 0.0, 1.0), len2 > 1e-6);
  let closest = in.a + ab * t;
  let d = length(in.pos - closest);
  let cov = 1.0 - smoothstep(max(in.radius - 0.35, 0.0), in.radius + 0.65, d);
  return vec4<f32>(in.bright * cov, 0.0, 0.0, 1.0);
}
`;

const WGSL_BLUR = /* wgsl */ `
struct BlurParams {
  step_uv: vec2<f32>,
  _pad0: f32,
  _pad1: f32,
};

@group(0) @binding(0) var u_tex: texture_2d<f32>;
@group(0) @binding(1) var u_sampler: sampler;
@group(0) @binding(2) var<uniform> u_blur: BlurParams;

struct VsOut {
  @builtin(position) clip: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(i32(vid & 2u) * 2 - 1);
  var out: VsOut;
  out.clip = vec4<f32>(x, y, 0.0, 1.0);
  out.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
  return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
  let s = u_blur.step_uv;
  var acc = textureSample(u_tex, u_sampler, in.uv).r * 0.22702703;
  acc += textureSample(u_tex, u_sampler, in.uv + s * 1.3846154).r * 0.31621622;
  acc += textureSample(u_tex, u_sampler, in.uv - s * 1.3846154).r * 0.31621622;
  acc += textureSample(u_tex, u_sampler, in.uv + s * 3.2307692).r * 0.07027027;
  acc += textureSample(u_tex, u_sampler, in.uv - s * 3.2307692).r * 0.07027027;
  return vec4<f32>(acc, 0.0, 0.0, 1.0);
}
`;

const WGSL_COMPOSITE = /* wgsl */ `
struct CompositeParams {
  phosphor: vec3<f32>,
  bloom_strength: f32,
  has_overlay: u32,
  overlay_opacity: f32,
  _pad0: f32,
  _pad1: f32,
};

@group(0) @binding(0) var u_beam: texture_2d<f32>;
@group(0) @binding(1) var u_bloom: texture_2d<f32>;
@group(0) @binding(2) var u_overlay: texture_2d<f32>;
@group(0) @binding(3) var u_sampler: sampler;
@group(0) @binding(4) var<uniform> u_comp: CompositeParams;

struct VsOut {
  @builtin(position) clip: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(i32(vid & 2u) * 2 - 1);
  var out: VsOut;
  out.clip = vec4<f32>(x, y, 0.0, 1.0);
  out.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
  return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
  var beam = clamp(textureSample(u_beam, u_sampler, in.uv).r, 0.0, 1.0);
  if (beam < 0.004) {
    beam = 0.0;
  }
  let bloom = textureSample(u_bloom, u_sampler, in.uv).r * u_comp.bloom_strength;
  let energy = beam + bloom;

  var rgb: vec3<f32>;
  if (u_comp.has_overlay == 0u) {
    rgb = clamp(u_comp.phosphor * energy, vec3<f32>(0.0), vec3<f32>(1.0));
  } else {
    let raw_ov = textureSample(u_overlay, u_sampler, in.uv);
    let ov_a = raw_ov.a * u_comp.overlay_opacity;
    let amb = raw_ov.rgb * (ov_a * 0.45);
    var tint: vec3<f32>;
    if (ov_a < 0.02) {
      tint = u_comp.phosphor;
    } else if (raw_ov.r < 0.094 && raw_ov.g < 0.094 && raw_ov.b < 0.094) {
      let floor_v = select(0.19, 0.44, ov_a < 0.5);
      tint = vec3<f32>(floor_v);
    } else {
      tint = mix(u_comp.phosphor, raw_ov.rgb, u_comp.overlay_opacity);
    }
    let hot = clamp((beam - 0.82) * 0.55, 0.0, 0.18);
    rgb = clamp(amb + energy * tint + vec3<f32>(hot), vec3<f32>(0.0), vec3<f32>(1.0));
  }
  return vec4<f32>(rgb, 1.0);
}
`;

// ---------------------------------------------------------------------------
// WebGL2 GLSL ES 3.00 shaders for VEC1
// ---------------------------------------------------------------------------

const GLSL_FULLSCREEN_VS = `#version 300 es
out vec2 v_uv;
void main() {
  vec2 pos = vec2(float((gl_VertexID & 1) * 4 - 1), float((gl_VertexID & 2) * 2 - 1));
  v_uv = pos * 0.5 + 0.5;
  gl_Position = vec4(pos, 0.0, 1.0);
}
`;

const GLSL_DECAY_FS = `#version 300 es
precision highp float;
uniform float u_persistence;
out vec4 out_color;
void main() {
  out_color = vec4(u_persistence, 0.0, 0.0, 1.0);
}
`;

const GLSL_BEAM_VS = `#version 300 es
layout(location = 0) in vec4 a_coords;
layout(location = 1) in vec4 a_params;

uniform vec2 u_resolution;
uniform float u_inv_max_coord;
uniform float u_line_radius;
uniform float u_brightness_scale;

out vec2 v_pos;
flat out vec2 v_a;
flat out vec2 v_b;
flat out float v_bright;
flat out float v_radius;

void main() {
  vec2 half_res = u_resolution * 0.5;
  vec2 a = vec2(
    half_res.x * (1.0 + a_coords.x * u_inv_max_coord),
    half_res.y * (1.0 - a_coords.y * u_inv_max_coord)
  );
  vec2 b = vec2(
    half_res.x * (1.0 + a_coords.z * u_inv_max_coord),
    half_res.y * (1.0 - a_coords.w * u_inv_max_coord)
  );
  vec2 delta = b - a;
  float len = length(delta);
  vec2 dir = (len > 1e-4) ? (delta / len) : vec2(1.0, 0.0);
  vec2 perp = vec2(-dir.y, dir.x);
  float pad = u_line_radius + 1.5;

  const vec2 corners[6] = vec2[6](
    vec2(0.0, -1.0),
    vec2(1.0, -1.0),
    vec2(1.0,  1.0),
    vec2(0.0, -1.0),
    vec2(1.0,  1.0),
    vec2(0.0,  1.0)
  );
  vec2 c = corners[gl_VertexID];
  vec2 end_pt = mix(a, b, c.x);
  float end_sign = (c.x < 0.5) ? -1.0 : 1.0;
  vec2 px = end_pt + dir * (end_sign * pad) + perp * (c.y * pad);

  vec2 ndc = vec2(
    (px.x / u_resolution.x) * 2.0 - 1.0,
    1.0 - (px.y / u_resolution.y) * 2.0
  );
  gl_Position = vec4(ndc, 0.0, 1.0);
  v_pos = px;
  v_a = a;
  v_b = b;
  v_bright = min(a_params.x * u_brightness_scale, 2.0);
  v_radius = u_line_radius;
}
`;

const GLSL_BEAM_FS = `#version 300 es
precision highp float;
in vec2 v_pos;
flat in vec2 v_a;
flat in vec2 v_b;
flat in float v_bright;
flat in float v_radius;
out vec4 out_energy;

void main() {
  vec2 ab = v_b - v_a;
  float len2 = dot(ab, ab);
  float t = (len2 > 1e-6) ? clamp(dot(v_pos - v_a, ab) / len2, 0.0, 1.0) : 0.0;
  vec2 closest = v_a + ab * t;
  float d = length(v_pos - closest);
  float cov = 1.0 - smoothstep(max(v_radius - 0.35, 0.0), v_radius + 0.65, d);
  out_energy = vec4(v_bright * cov, 0.0, 0.0, 1.0);
}
`;

const GLSL_BLUR_FS = `#version 300 es
precision highp float;
in vec2 v_uv;
uniform sampler2D u_tex;
uniform vec2 u_step_uv;
out vec4 out_color;

void main() {
  float acc = texture(u_tex, v_uv).r * 0.22702703;
  acc += texture(u_tex, v_uv + u_step_uv * 1.3846154).r * 0.31621622;
  acc += texture(u_tex, v_uv - u_step_uv * 1.3846154).r * 0.31621622;
  acc += texture(u_tex, v_uv + u_step_uv * 3.2307692).r * 0.07027027;
  acc += texture(u_tex, v_uv - u_step_uv * 3.2307692).r * 0.07027027;
  out_color = vec4(acc, 0.0, 0.0, 1.0);
}
`;

const GLSL_COMPOSITE_FS = `#version 300 es
precision highp float;
in vec2 v_uv;
uniform sampler2D u_beam;
uniform sampler2D u_bloom;
uniform sampler2D u_overlay;
uniform vec3 u_phosphor;
uniform float u_bloom_strength;
uniform int u_has_overlay;
uniform float u_overlay_opacity;
out vec4 out_color;

void main() {
  float beam = clamp(texture(u_beam, v_uv).r, 0.0, 1.0);
  if (beam < 0.004) beam = 0.0;
  float bloom = texture(u_bloom, v_uv).r * u_bloom_strength;
  float energy = beam + bloom;

  vec3 rgb;
  if (u_has_overlay == 0) {
    rgb = clamp(u_phosphor * energy, 0.0, 1.0);
  } else {
    vec4 raw_ov = texture(u_overlay, vec2(v_uv.x, 1.0 - v_uv.y));
    float ov_a = raw_ov.a * u_overlay_opacity;
    vec3 amb = raw_ov.rgb * (ov_a * 0.45);
    vec3 tint;
    if (ov_a < 0.02) {
      tint = u_phosphor;
    } else if (raw_ov.r < 0.094 && raw_ov.g < 0.094 && raw_ov.b < 0.094) {
      float floor_v = (ov_a < 0.5) ? 0.44 : 0.19;
      tint = vec3(floor_v);
    } else {
      tint = mix(u_phosphor, raw_ov.rgb, u_overlay_opacity);
    }
    float hot = clamp((beam - 0.82) * 0.55, 0.0, 0.18);
    rgb = clamp(amb + energy * tint + vec3(hot), 0.0, 1.0);
  }
  out_color = vec4(rgb, 1.0);
}
`;

function bloomParamsFor(level) {
  if (level >= 2.5) return { spread: 2.2, strength: 0.95 }; // High
  if (level >= 1.5) return { spread: 1.5, strength: 0.65 }; // Medium
  if (level >= 0.5) return { spread: 1.0, strength: 0.38 }; // Low
  return { spread: 0.0, strength: 0.0 };
}

// ---------------------------------------------------------------------------
// WebGPU Presenter
// ---------------------------------------------------------------------------

class WebGpuPresenter {
  constructor(canvas, device, context, format) {
    this.backend = "webgpu";
    this.supportedFormats = ["VEC1"];
    this._canvas = canvas;
    this._device = device;
    this._context = context;
    this._format = format;
    this._width = Math.max(1, canvas.width || 480);
    this._height = Math.max(1, canvas.height || 640);
    this._clearNext = true;
    this._hasOverlay = false;
    this._overlayOpacity = 1.0;

    this._linearSampler = device.createSampler({
      magFilter: "linear",
      minFilter: "linear",
      addressModeU: "clamp-to-edge",
      addressModeV: "clamp-to-edge",
    });

    this._decayUniform = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._beamUniform = device.createBuffer({
      size: 32,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._blurHUniform = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._blurVUniform = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._compUniform = device.createBuffer({
      size: 32,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });

    this._segCapacity = 65536;
    this._segBuffer = device.createBuffer({
      size: this._segCapacity,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });

    const decayMod = device.createShaderModule({ code: WGSL_DECAY });
    const beamMod = device.createShaderModule({ code: WGSL_BEAM });
    const blurMod = device.createShaderModule({ code: WGSL_BLUR });
    const compMod = device.createShaderModule({ code: WGSL_COMPOSITE });

    this._decayPipeline = device.createRenderPipeline({
      layout: "auto",
      vertex: { module: decayMod, entryPoint: "vs_main" },
      fragment: {
        module: decayMod,
        entryPoint: "fs_main",
        targets: [{
          format: "r16float",
          blend: {
            color: { operation: "add", srcFactor: "dst", dstFactor: "zero" },
            alpha: { operation: "add", srcFactor: "one", dstFactor: "zero" },
          },
        }],
      },
      primitive: { topology: "triangle-list" },
    });

    this._beamPipeline = device.createRenderPipeline({
      layout: "auto",
      vertex: { module: beamMod, entryPoint: "vs_main" },
      fragment: {
        module: beamMod,
        entryPoint: "fs_main",
        targets: [{
          format: "r16float",
          blend: {
            color: { operation: "max", srcFactor: "one", dstFactor: "one" },
            alpha: { operation: "max", srcFactor: "one", dstFactor: "one" },
          },
        }],
      },
      primitive: { topology: "triangle-list" },
    });

    this._blurPipeline = device.createRenderPipeline({
      layout: "auto",
      vertex: { module: blurMod, entryPoint: "vs_main" },
      fragment: {
        module: blurMod,
        entryPoint: "fs_main",
        targets: [{ format: "r16float" }],
      },
      primitive: { topology: "triangle-list" },
    });

    this._compPipeline = device.createRenderPipeline({
      layout: "auto",
      vertex: { module: compMod, entryPoint: "vs_main" },
      fragment: {
        module: compMod,
        entryPoint: "fs_main",
        targets: [{ format }],
      },
      primitive: { topology: "triangle-list" },
    });

    this._decayBind = device.createBindGroup({
      layout: this._decayPipeline.getBindGroupLayout(0),
      entries: [{ binding: 0, resource: { buffer: this._decayUniform } }],
    });
    this._rebuildBeamBind();

    this._overlayTex = this._make1x1Overlay();
    this._createTargets(this._width, this._height);
  }

  _make1x1Overlay() {
    const tex = this._device.createTexture({
      size: [1, 1],
      format: "rgba8unorm",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
    });
    this._device.queue.writeTexture(
      { texture: tex },
      new Uint8Array([0, 0, 0, 0]),
      { bytesPerRow: 4 },
      [1, 1],
    );
    return tex;
  }

  _rebuildBeamBind() {
    this._beamBind = this._device.createBindGroup({
      layout: this._beamPipeline.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: { buffer: this._segBuffer } },
        { binding: 1, resource: { buffer: this._beamUniform } },
      ],
    });
  }

  _createTargets(width, height) {
    this._beamTex?.destroy();
    this._bloomA?.destroy();
    this._bloomB?.destroy();

    this._width = Math.max(1, width | 0);
    this._height = Math.max(1, height | 0);
    const bw = Math.max(1, (this._width + 1) >> 1);
    const bh = Math.max(1, (this._height + 1) >> 1);
    this._bloomW = bw;
    this._bloomH = bh;

    const usage = GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING;
    this._beamTex = this._device.createTexture({ size: [this._width, this._height], format: "r16float", usage });
    this._bloomA = this._device.createTexture({ size: [bw, bh], format: "r16float", usage });
    this._bloomB = this._device.createTexture({ size: [bw, bh], format: "r16float", usage });

    this._beamView = this._beamTex.createView();
    this._bloomAView = this._bloomA.createView();
    this._bloomBView = this._bloomB.createView();

    this._blurHBind = this._device.createBindGroup({
      layout: this._blurPipeline.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: this._beamView },
        { binding: 1, resource: this._linearSampler },
        { binding: 2, resource: { buffer: this._blurHUniform } },
      ],
    });
    this._blurVBind = this._device.createBindGroup({
      layout: this._blurPipeline.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: this._bloomAView },
        { binding: 1, resource: this._linearSampler },
        { binding: 2, resource: { buffer: this._blurVUniform } },
      ],
    });
    this._rebuildCompBind();
    this._clearNext = true;
  }

  _rebuildCompBind() {
    this._compBind = this._device.createBindGroup({
      layout: this._compPipeline.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: this._beamView },
        { binding: 1, resource: this._bloomBView },
        { binding: 2, resource: this._overlayTex.createView() },
        { binding: 3, resource: this._linearSampler },
        { binding: 4, resource: { buffer: this._compUniform } },
      ],
    });
  }

  resize(width, height) {
    const w = Math.max(1, width | 0);
    const h = Math.max(1, height | 0);
    if (this._canvas.width !== w || this._canvas.height !== h) {
      this._canvas.width = w;
      this._canvas.height = h;
    }
    if (w !== this._width || h !== this._height) {
      this._createTargets(w, h);
    }
  }

  setOverlay(image, opacity = 1.0) {
    this._overlayOpacity = Math.max(0.0, Math.min(1.0, opacity));
    if (image === undefined) return;
    this._overlayTex?.destroy();
    if (!image) {
      this._overlayTex = this._make1x1Overlay();
      this._hasOverlay = false;
    } else {
      const tex = this._device.createTexture({
        size: [image.width, image.height],
        format: "rgba8unorm",
        usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
      });
      this._device.queue.writeTexture(
        { texture: tex },
        image.rgba,
        { bytesPerRow: image.width * 4 },
        [image.width, image.height],
      );
      this._overlayTex = tex;
      this._hasOverlay = true;
    }
    this._rebuildCompBind();
  }

  present(packet) {
    if (!packet || packet.format !== "VEC1") {
      throw new Error(`unsupported GPU packet format "${packet?.format}"`);
    }
    const hdr = parseVec1Header(packet.bytes);
    const segBytes = hdr.segmentCount * VEC1_SEGMENT_BYTES;
    if (segBytes > this._segCapacity) {
      this._segBuffer.destroy();
      this._segCapacity = nextPow2(segBytes);
      this._segBuffer = this._device.createBuffer({
        size: this._segCapacity,
        usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
      });
      this._rebuildBeamBind();
    }
    if (segBytes > 0) {
      this._device.queue.writeBuffer(
        this._segBuffer,
        0,
        packet.bytes.buffer,
        packet.bytes.byteOffset + VEC1_HEADER_BYTES,
        segBytes,
      );
    }

    const scaleRatio = Math.max(1.0, this._height / 640.0);
    const radiusPx = Math.max(0.65, hdr.lineRadius * scaleRatio);
    const bloom = bloomParamsFor(hdr.bloomLevel);

    this._device.queue.writeBuffer(this._decayUniform, 0, new Float32Array([hdr.persistence, 0, 0, 0]));
    this._device.queue.writeBuffer(
      this._beamUniform,
      0,
      new Float32Array([
        this._width,
        this._height,
        1.0 / Math.max(1.0, hdr.maxCoord),
        radiusPx,
        hdr.brightnessScale,
        0,
        0,
        0,
      ]),
    );

    const clearBeam = this._clearNext || hdr.clearPersistence;
    this._clearNext = false;

    const encoder = this._device.createCommandEncoder();

    // Pass 1: Decay + Instanced MAX-blended SDF vector beams.
    const beamPass = encoder.beginRenderPass({
      colorAttachments: [{
        view: this._beamView,
        loadOp: clearBeam ? "clear" : "load",
        clearValue: { r: 0, g: 0, b: 0, a: 1 },
        storeOp: "store",
      }],
    });
    if (!clearBeam && hdr.persistence < 0.999) {
      beamPass.setPipeline(this._decayPipeline);
      beamPass.setBindGroup(0, this._decayBind);
      beamPass.draw(3);
    }
    if (hdr.segmentCount > 0) {
      beamPass.setPipeline(this._beamPipeline);
      beamPass.setBindGroup(0, this._beamBind);
      beamPass.draw(6, hdr.segmentCount);
    }
    beamPass.end();

    // Pass 2: Separable 2-pass Gaussian CRT bloom (skipped when bloom is Off).
    if (bloom.strength > 0.0) {
      const spread = bloom.spread * scaleRatio;
      this._device.queue.writeBuffer(
        this._blurHUniform,
        0,
        new Float32Array([spread / this._bloomW, 0, 0, 0]),
      );
      this._device.queue.writeBuffer(
        this._blurVUniform,
        0,
        new Float32Array([0, spread / this._bloomH, 0, 0]),
      );
      const passH = encoder.beginRenderPass({
        colorAttachments: [{
          view: this._bloomAView,
          loadOp: "clear",
          clearValue: { r: 0, g: 0, b: 0, a: 1 },
          storeOp: "store",
        }],
      });
      passH.setPipeline(this._blurPipeline);
      passH.setBindGroup(0, this._blurHBind);
      passH.draw(3);
      passH.end();

      const passV = encoder.beginRenderPass({
        colorAttachments: [{
          view: this._bloomBView,
          loadOp: "clear",
          clearValue: { r: 0, g: 0, b: 0, a: 1 },
          storeOp: "store",
        }],
      });
      passV.setPipeline(this._blurPipeline);
      passV.setBindGroup(0, this._blurVBind);
      passV.draw(3);
      passV.end();
    }

    // Pass 3: Composite P4 phosphor / translucent plastic overlay straight to canvas swapchain.
    const compBuf = new ArrayBuffer(32);
    const compF32 = new Float32Array(compBuf);
    const compU32 = new Uint32Array(compBuf);
    compF32[0] = hdr.phosphor[0];
    compF32[1] = hdr.phosphor[1];
    compF32[2] = hdr.phosphor[2];
    compF32[3] = bloom.strength;
    compU32[4] = this._hasOverlay ? 1 : 0;
    compF32[5] = this._overlayOpacity;
    this._device.queue.writeBuffer(this._compUniform, 0, compBuf);

    const swapView = this._context.getCurrentTexture().createView();
    const compPass = encoder.beginRenderPass({
      colorAttachments: [{
        view: swapView,
        loadOp: "clear",
        clearValue: { r: 0, g: 0, b: 0, a: 1 },
        storeOp: "store",
      }],
    });
    compPass.setPipeline(this._compPipeline);
    compPass.setBindGroup(0, this._compBind);
    compPass.draw(3);
    compPass.end();

    this._device.queue.submit([encoder.finish()]);
    return hdr;
  }

  destroy() {
    this._beamTex?.destroy();
    this._bloomA?.destroy();
    this._bloomB?.destroy();
    this._overlayTex?.destroy();
    this._segBuffer?.destroy();
    this._decayUniform?.destroy();
    this._beamUniform?.destroy();
    this._blurHUniform?.destroy();
    this._blurVUniform?.destroy();
    this._compUniform?.destroy();
  }
}

// ---------------------------------------------------------------------------
// WebGL2 Fallback Presenter
// ---------------------------------------------------------------------------

function compileGlProgram(gl, vsSrc, fsSrc) {
  const compile = (type, src) => {
    const sh = gl.createShader(type);
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
      const log = gl.getShaderInfoLog(sh);
      gl.deleteShader(sh);
      throw new Error(`WebGL2 shader error: ${log}`);
    }
    return sh;
  };
  const vs = compile(gl.VERTEX_SHADER, vsSrc);
  const fs = compile(gl.FRAGMENT_SHADER, fsSrc);
  const prog = gl.createProgram();
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    const log = gl.getProgramInfoLog(prog);
    gl.deleteProgram(prog);
    throw new Error(`WebGL2 link error: ${log}`);
  }
  return prog;
}

class WebGl2Presenter {
  constructor(canvas, gl) {
    this.backend = "webgl2";
    this.supportedFormats = ["VEC1"];
    this._canvas = canvas;
    this._gl = gl;
    this._width = Math.max(1, canvas.width || 480);
    this._height = Math.max(1, canvas.height || 640);
    this._clearNext = true;
    this._hasOverlay = false;
    this._overlayOpacity = 1.0;

    // Prefer R16F energy targets when renderable + filterable; fall back gracefully to RGBA8.
    const floatExt = gl.getExtension("EXT_color_buffer_float") || gl.getExtension("EXT_color_buffer_half_float");
    this._energyInternal = floatExt ? gl.R16F : gl.RGBA8;
    this._energyFormat = floatExt ? gl.RED : gl.RGBA;
    this._energyType = floatExt ? gl.HALF_FLOAT : gl.UNSIGNED_BYTE;

    this._decayProg = compileGlProgram(gl, GLSL_FULLSCREEN_VS, GLSL_DECAY_FS);
    this._beamProg = compileGlProgram(gl, GLSL_BEAM_VS, GLSL_BEAM_FS);
    this._blurProg = compileGlProgram(gl, GLSL_FULLSCREEN_VS, GLSL_BLUR_FS);
    this._compProg = compileGlProgram(gl, GLSL_FULLSCREEN_VS, GLSL_COMPOSITE_FS);

    this._uDecayPers = gl.getUniformLocation(this._decayProg, "u_persistence");
    this._uBeamRes = gl.getUniformLocation(this._beamProg, "u_resolution");
    this._uBeamInvMax = gl.getUniformLocation(this._beamProg, "u_inv_max_coord");
    this._uBeamRadius = gl.getUniformLocation(this._beamProg, "u_line_radius");
    this._uBeamBright = gl.getUniformLocation(this._beamProg, "u_brightness_scale");
    this._uBlurTex = gl.getUniformLocation(this._blurProg, "u_tex");
    this._uBlurStep = gl.getUniformLocation(this._blurProg, "u_step_uv");
    this._uCompBeam = gl.getUniformLocation(this._compProg, "u_beam");
    this._uCompBloom = gl.getUniformLocation(this._compProg, "u_bloom");
    this._uCompOverlay = gl.getUniformLocation(this._compProg, "u_overlay");
    this._uCompPhosphor = gl.getUniformLocation(this._compProg, "u_phosphor");
    this._uCompBloomStr = gl.getUniformLocation(this._compProg, "u_bloom_strength");
    this._uCompHasOv = gl.getUniformLocation(this._compProg, "u_has_overlay");
    this._uCompOvOpacity = gl.getUniformLocation(this._compProg, "u_overlay_opacity");

    this._emptyVao = gl.createVertexArray();
    this._beamVao = gl.createVertexArray();
    this._segVbo = gl.createBuffer();
    this._segCapacity = 65536;

    gl.bindVertexArray(this._beamVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._segVbo);
    gl.bufferData(gl.ARRAY_BUFFER, this._segCapacity, gl.DYNAMIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 4, gl.FLOAT, false, 32, 0);
    gl.vertexAttribDivisor(0, 1);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 4, gl.FLOAT, false, 32, 16);
    gl.vertexAttribDivisor(1, 1);
    gl.bindVertexArray(null);

    this._overlayTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._overlayTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([0, 0, 0, 0]));

    this._createTargets(this._width, this._height);
  }

  _makeFbo(w, h) {
    const gl = this._gl;
    const tex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, this._energyInternal, w, h, 0, this._energyFormat, this._energyType, null);
    const fbo = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
    if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE && this._energyInternal !== gl.RGBA8) {
      // Driver advertised extension without renderable R16F; seamlessly retry RGBA8.
      this._energyInternal = gl.RGBA8;
      this._energyFormat = gl.RGBA;
      this._energyType = gl.UNSIGNED_BYTE;
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    }
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    return { tex, fbo };
  }

  _createTargets(width, height) {
    const gl = this._gl;
    if (this._beamTarget) {
      gl.deleteFramebuffer(this._beamTarget.fbo);
      gl.deleteTexture(this._beamTarget.tex);
      gl.deleteFramebuffer(this._bloomA.fbo);
      gl.deleteTexture(this._bloomA.tex);
      gl.deleteFramebuffer(this._bloomB.fbo);
      gl.deleteTexture(this._bloomB.tex);
    }
    this._width = Math.max(1, width | 0);
    this._height = Math.max(1, height | 0);
    this._bloomW = Math.max(1, (this._width + 1) >> 1);
    this._bloomH = Math.max(1, (this._height + 1) >> 1);
    this._beamTarget = this._makeFbo(this._width, this._height);
    this._bloomA = this._makeFbo(this._bloomW, this._bloomH);
    this._bloomB = this._makeFbo(this._bloomW, this._bloomH);
    this._clearNext = true;
  }

  resize(width, height) {
    const w = Math.max(1, width | 0);
    const h = Math.max(1, height | 0);
    if (this._canvas.width !== w || this._canvas.height !== h) {
      this._canvas.width = w;
      this._canvas.height = h;
    }
    if (w !== this._width || h !== this._height) {
      this._createTargets(w, h);
    }
  }

  setOverlay(image, opacity = 1.0) {
    this._overlayOpacity = Math.max(0.0, Math.min(1.0, opacity));
    if (image === undefined) return;
    const gl = this._gl;
    gl.bindTexture(gl.TEXTURE_2D, this._overlayTex);
    if (!image) {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([0, 0, 0, 0]));
      this._hasOverlay = false;
    } else {
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, image.width, image.height, 0, gl.RGBA, gl.UNSIGNED_BYTE, image.rgba);
      this._hasOverlay = true;
    }
  }

  present(packet) {
    if (!packet || packet.format !== "VEC1") {
      throw new Error(`unsupported GPU packet format "${packet?.format}"`);
    }
    const gl = this._gl;
    const hdr = parseVec1Header(packet.bytes);
    const segBytes = hdr.segmentCount * VEC1_SEGMENT_BYTES;
    if (segBytes > 0) {
      gl.bindBuffer(gl.ARRAY_BUFFER, this._segVbo);
      const segView = new Uint8Array(
        packet.bytes.buffer,
        packet.bytes.byteOffset + VEC1_HEADER_BYTES,
        segBytes,
      );
      if (segBytes > this._segCapacity) {
        this._segCapacity = nextPow2(segBytes);
        gl.bufferData(gl.ARRAY_BUFFER, this._segCapacity, gl.DYNAMIC_DRAW);
      }
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, segView);
    }

    const scaleRatio = Math.max(1.0, this._height / 640.0);
    const radiusPx = Math.max(0.65, hdr.lineRadius * scaleRatio);
    const bloom = bloomParamsFor(hdr.bloomLevel);
    const clearBeam = this._clearNext || hdr.clearPersistence;
    this._clearNext = false;

    // Pass 1: Decay + Instanced MAX-blended SDF vector beams.
    gl.bindFramebuffer(gl.FRAMEBUFFER, this._beamTarget.fbo);
    gl.viewport(0, 0, this._width, this._height);
    if (clearBeam) {
      gl.disable(gl.BLEND);
      gl.clearColor(0, 0, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
    } else if (hdr.persistence < 0.999) {
      gl.enable(gl.BLEND);
      gl.blendEquation(gl.FUNC_ADD);
      gl.blendFuncSeparate(gl.DST_COLOR, gl.ZERO, gl.ONE, gl.ZERO);
      gl.useProgram(this._decayProg);
      gl.uniform1f(this._uDecayPers, hdr.persistence);
      gl.bindVertexArray(this._emptyVao);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    }

    if (hdr.segmentCount > 0) {
      gl.enable(gl.BLEND);
      gl.blendEquation(gl.MAX);
      gl.blendFunc(gl.ONE, gl.ONE);
      gl.useProgram(this._beamProg);
      gl.uniform2f(this._uBeamRes, this._width, this._height);
      gl.uniform1f(this._uBeamInvMax, 1.0 / Math.max(1.0, hdr.maxCoord));
      gl.uniform1f(this._uBeamRadius, radiusPx);
      gl.uniform1f(this._uBeamBright, hdr.brightnessScale);
      gl.bindVertexArray(this._beamVao);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, hdr.segmentCount);
    }

    // Pass 2: Separable 2-pass Gaussian CRT bloom.
    gl.disable(gl.BLEND);
    gl.bindVertexArray(this._emptyVao);
    if (bloom.strength > 0.0) {
      const spread = bloom.spread * scaleRatio;
      gl.useProgram(this._blurProg);
      gl.uniform1i(this._uBlurTex, 0);
      gl.activeTexture(gl.TEXTURE0);

      gl.bindFramebuffer(gl.FRAMEBUFFER, this._bloomA.fbo);
      gl.viewport(0, 0, this._bloomW, this._bloomH);
      gl.bindTexture(gl.TEXTURE_2D, this._beamTarget.tex);
      gl.uniform2f(this._uBlurStep, spread / this._bloomW, 0.0);
      gl.drawArrays(gl.TRIANGLES, 0, 3);

      gl.bindFramebuffer(gl.FRAMEBUFFER, this._bloomB.fbo);
      gl.bindTexture(gl.TEXTURE_2D, this._bloomA.tex);
      gl.uniform2f(this._uBlurStep, 0.0, spread / this._bloomH);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    }

    // Pass 3: Composite straight to default canvas framebuffer.
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, this._width, this._height);
    gl.useProgram(this._compProg);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this._beamTarget.tex);
    gl.uniform1i(this._uCompBeam, 0);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, this._bloomB.tex);
    gl.uniform1i(this._uCompBloom, 1);
    gl.activeTexture(gl.TEXTURE2);
    gl.bindTexture(gl.TEXTURE_2D, this._overlayTex);
    gl.uniform1i(this._uCompOverlay, 2);
    gl.uniform3f(this._uCompPhosphor, hdr.phosphor[0], hdr.phosphor[1], hdr.phosphor[2]);
    gl.uniform1f(this._uCompBloomStr, bloom.strength);
    gl.uniform1i(this._uCompHasOv, this._hasOverlay ? 1 : 0);
    gl.uniform1f(this._uCompOvOpacity, this._overlayOpacity);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    return hdr;
  }

  destroy() {
    const gl = this._gl;
    gl.deleteProgram(this._decayProg);
    gl.deleteProgram(this._beamProg);
    gl.deleteProgram(this._blurProg);
    gl.deleteProgram(this._compProg);
    gl.deleteVertexArray(this._emptyVao);
    gl.deleteVertexArray(this._beamVao);
    gl.deleteBuffer(this._segVbo);
    gl.deleteTexture(this._overlayTex);
    if (this._beamTarget) {
      gl.deleteFramebuffer(this._beamTarget.fbo);
      gl.deleteTexture(this._beamTarget.tex);
      gl.deleteFramebuffer(this._bloomA.fbo);
      gl.deleteTexture(this._bloomA.tex);
      gl.deleteFramebuffer(this._bloomB.fbo);
      gl.deleteTexture(this._bloomB.tex);
    }
  }
}

registerGpuRenderer("VEC1", {
  webgpu: ({ canvas, device, context, format }) => new WebGpuPresenter(canvas, device, context, format),
  webgl2: ({ canvas, gl }) => new WebGl2Presenter(canvas, gl),
});

class GpuPresenterShell {
  constructor(backend, ctx) {
    this.backend = backend;
    this._ctx = ctx;
    this._canvas = ctx.canvas;
    this._width = Math.max(1, ctx.canvas.width || 480);
    this._height = Math.max(1, ctx.canvas.height || 640);
    this._renderers = new Map();
    this._overlayImage = null;
    this._overlayOpacity = 1.0;
    this._onFeedback = ctx.onFeedback || null;
    this._hasFrame = false;
    this._snapshotCanvas = null;
    this._snapshotValid = false;
    this._pendingCaptures = [];
  }

  get supportedFormats() {
    return registeredGpuFormats(this.backend);
  }

  _rendererFor(format) {
    let r = this._renderers.get(format);
    if (r) return r;
    const entry = RENDERER_REGISTRY.get(format);
    const factory = entry && entry[this.backend];
    if (!factory) {
      throw new Error(`no ${this.backend} renderer registered for packet format "${format}"`);
    }
    r = factory({ ...this._ctx, width: this._width, height: this._height });
    r.resize?.(this._width, this._height);
    if (this._overlayImage && typeof r.setOverlay === "function") {
      r.setOverlay(this._overlayImage, this._overlayOpacity);
    }
    if (this._onFeedback && typeof r.setFeedbackHandler === "function") {
      r.setFeedbackHandler(this._onFeedback);
    }
    this._renderers.set(format, r);
    return r;
  }

  setFeedbackHandler(fn) {
    this._onFeedback = typeof fn === "function" ? fn : null;
    for (const r of this._renderers.values()) {
      r.setFeedbackHandler?.(this._onFeedback);
    }
  }

  resize(width, height) {
    const w = Math.max(1, width | 0);
    const h = Math.max(1, height | 0);
    this._width = w;
    this._height = h;
    if (this._canvas.width !== w || this._canvas.height !== h) {
      this._canvas.width = w;
      this._canvas.height = h;
    }
    for (const r of this._renderers.values()) {
      r.resize?.(w, h);
    }
  }

  setOverlay(image, opacity = 1.0) {
    this._overlayOpacity = Math.max(0.0, Math.min(1.0, opacity));
    if (image !== undefined) {
      this._overlayImage = image;
    }
    for (const r of this._renderers.values()) {
      r.setOverlay?.(image, this._overlayOpacity);
    }
  }

  _make2dCanvas(w, h) {
    if (typeof document !== "undefined" && typeof document.createElement === "function") {
      const c = document.createElement("canvas");
      c.width = w;
      c.height = h;
      return c;
    }
    if (typeof OffscreenCanvas !== "undefined") {
      return new OffscreenCanvas(w, h);
    }
    return null;
  }

  /**
   * Captures the currently drawn GPU canvas into an internal 2D snapshot canvas so subsequent
   * `captureCanvas()` / `captureBlob()` calls (for example while paused in a menu) stay valid
   * even after a WebGPU swapchain texture is released.
   */
  snapshot() {
    if (!this._hasFrame) return null;
    const w = Math.max(1, this._canvas.width | 0);
    const h = Math.max(1, this._canvas.height | 0);
    let dst = this._snapshotCanvas;
    if (!dst || dst.width !== w || dst.height !== h) {
      dst = this._make2dCanvas(w, h);
      if (!dst) return null;
      this._snapshotCanvas = dst;
    }
    const ctx2d = dst.getContext("2d");
    if (!ctx2d) return null;
    ctx2d.drawImage(this._canvas, 0, 0, w, h);
    this._snapshotValid = true;
    return dst;
  }

  /**
   * Returns a 2D canvas containing the latest presented frame (optionally downscaled to
   * `maxWidth` while preserving aspect ratio). Uses the cached `snapshot()` if available,
   * otherwise reads directly from the GPU canvas.
   */
  captureCanvas(maxWidth = 0) {
    if (!this._hasFrame) return null;
    const src = this._snapshotValid && this._snapshotCanvas ? this._snapshotCanvas : this._canvas;
    const sw = Math.max(1, src.width | 0);
    const sh = Math.max(1, src.height | 0);
    const dw = maxWidth > 0 ? Math.min(maxWidth | 0, sw) : sw;
    const dh = Math.max(1, Math.round((sh * dw) / sw));
    const out = this._make2dCanvas(dw, dh);
    if (!out) return null;
    const ctx2d = out.getContext("2d");
    if (!ctx2d) return null;
    ctx2d.drawImage(src, 0, 0, dw, dh);
    return out;
  }

  /**
   * Encodes the latest presented frame as an image `Blob` (default `"image/png"`), suitable for
   * savestate thumbnails and browser screenshots.
   */
  async captureBlob(maxWidth = 0, mimeType = "image/png") {
    const out = this.captureCanvas(maxWidth);
    if (!out) return null;
    if (typeof out.convertToBlob === "function") {
      return await out.convertToBlob({ type: mimeType });
    }
    if (typeof out.toBlob === "function") {
      return await new Promise((resolve) => out.toBlob(resolve, mimeType));
    }
    return null;
  }

  /**
   * Schedules a snapshot on the very next `present()` call (inside the presenting turn before
   * swapchain release) and resolves with the captured 2D canvas.
   */
  captureNextFrame(maxWidth = 0) {
    return new Promise((resolve) => {
      this._pendingCaptures.push({ maxWidth, resolve });
    });
  }

  present(packet) {
    if (!packet || !packet.format) {
      throw new Error("missing GPU packet");
    }
    const r = this._rendererFor(packet.format);
    const res = r.present(packet);
    this._hasFrame = true;
    this._snapshotValid = false;
    if (this._pendingCaptures.length > 0) {
      this.snapshot();
      const waiters = this._pendingCaptures.splice(0, this._pendingCaptures.length);
      for (const w of waiters) {
        w.resolve(this.captureCanvas(w.maxWidth));
      }
    }
    return res;
  }

  destroy() {
    for (const r of this._renderers.values()) {
      r.destroy?.();
    }
    this._renderers.clear();
    this._snapshotCanvas = null;
    this._snapshotValid = false;
    for (const w of this._pendingCaptures.splice(0, this._pendingCaptures.length)) {
      w.resolve(null);
    }
  }
}

/**
 * Creates a hardware GPU presenter bound to `canvas` (`HTMLCanvasElement` or `OffscreenCanvas`).
 *
 * `options.prefer` selects `"auto"` (WebGPU then WebGL2, default), `"webgpu"`, or `"webgl2"`.
 * Returns `null` when no requested GPU backend is available (callers can fall back to CPU RGBA).
 */
export async function createGpuPresenter(canvas, options = {}) {
  const prefer = options.prefer || "auto";

  if ((prefer === "auto" || prefer === "webgpu") && typeof navigator !== "undefined" && navigator.gpu) {
    try {
      const adapter = await navigator.gpu.requestAdapter({
        powerPreference: options.powerPreference || "high-performance",
      });
      if (adapter) {
        const requiredFeatures = [];
        if (adapter.features?.has("depth32float-stencil8")) {
          requiredFeatures.push("depth32float-stencil8");
        }
        const requiredLimits = {};
        if (adapter.limits?.maxStorageBufferBindingSize) {
          requiredLimits.maxStorageBufferBindingSize = Math.min(
            adapter.limits.maxStorageBufferBindingSize,
            256 * 1024 * 1024,
          );
        }
        if (adapter.limits?.maxBufferSize) {
          requiredLimits.maxBufferSize = Math.min(
            adapter.limits.maxBufferSize,
            256 * 1024 * 1024,
          );
        }
        const device = await adapter.requestDevice({ requiredFeatures, requiredLimits });
        const context = canvas.getContext("webgpu");
        if (context) {
          const format = navigator.gpu.getPreferredCanvasFormat();
          context.configure({ device, format, alphaMode: "opaque" });
          return new GpuPresenterShell("webgpu", {
            canvas,
            device,
            context,
            format,
            onFeedback: options.onFeedback || null,
          });
        }
      }
    } catch (err) {
      if (prefer === "webgpu") {
        throw err;
      }
      console.warn("emuforge-gpu: WebGPU unavailable, falling back to WebGL2:", err);
    }
  }

  if (prefer === "auto" || prefer === "webgl2") {
    const gl = canvas.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      preserveDrawingBuffer: options.preserveDrawingBuffer ?? true,
      powerPreference: options.powerPreference || "high-performance",
    });
    if (gl) {
      return new GpuPresenterShell("webgl2", {
        canvas,
        gl,
        onFeedback: options.onFeedback || null,
      });
    }
  }

  return null;
}
