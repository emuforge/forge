//! **GPU-accelerated 2D UI display list** shared between [`crate::shell::View`] implementations
//! and [`crate::video::Video`] backends (OpenGL/GLES and Metal), with automatic detection of
//! software renderers (`llvmpipe`, `swrast`, etc.) so GPU-less machines cleanly fall back to the
//! CPU painter without needing `llvmpipe`.

use std::sync::atomic::{AtomicBool, Ordering};

/// Process-wide override toggled by `--cpu` / `--software` CLI flags to force CPU-only rendering
/// (skipping OpenGL/GPU UI initialization cleanly without mutating process environment variables).
static FORCE_SOFTWARE_ONLY: AtomicBool = AtomicBool::new(false);

/// Forces pure-CPU software rendering for the process (skipping OpenGL/GPU UI acceleration).
pub fn set_software_only(on: bool) {
    FORCE_SOFTWARE_ONLY.store(on, Ordering::Release);
}

/// Returns `true` when [`set_software_only`] was enabled.
#[must_use]
pub fn is_software_only() -> bool {
    FORCE_SOFTWARE_ONLY.load(Ordering::Acquire)
}

/// Pixel format for a UI texture uploaded to the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiTextureFormat {
    /// 4 bytes per pixel straight RGBA (`[r, g, b, a]`).
    Rgba8,
    /// 1 byte per pixel coverage mask (used for the shared font glyph atlas).
    Alpha8,
}

/// Texture upload queued for the GPU UI renderer before drawing the current frame.
#[derive(Clone, Debug)]
pub enum UiTextureUpload {
    /// Allocates or replaces the full texture `id` with `(width, height)` pixels.
    Full {
        /// Stable unique texture identifier.
        id: u64,
        /// Texture width in pixels.
        width: u32,
        /// Texture height in pixels.
        height: u32,
        /// Pixel storage format.
        format: UiTextureFormat,
        /// Tightly packed pixel bytes (`width * height * bpp`).
        pixels: Vec<u8>,
    },
    /// Updates a sub-rectangle inside an existing texture (used for incremental glyph atlas writes).
    SubRect {
        /// Existing texture identifier.
        id: u64,
        /// Left pixel coordinate inside the texture.
        x: u32,
        /// Top pixel coordinate inside the texture.
        y: u32,
        /// Sub-rectangle width in pixels.
        width: u32,
        /// Sub-rectangle height in pixels.
        height: u32,
        /// Pixel storage format matching the target texture.
        format: UiTextureFormat,
        /// Tightly packed pixel bytes (`width * height * bpp`).
        pixels: Vec<u8>,
    },
}

/// Gradient / fade interpolation mode for [`UiCmd::Rect`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum UiGrad {
    /// Solid `color0`.
    #[default]
    Solid = 0,
    /// Vertical linear gradient from `color0` (top) to `color1` (bottom).
    LinearV = 1,
    /// Horizontal linear gradient from `color0` (left) to `color1` (right).
    LinearH = 2,
    /// Vertical smoothstep fade from `color0` (top) to `color1` (bottom).
    SmoothV = 3,
    /// Horizontal smoothstep fade from `color0` (left) to `color1` (right).
    SmoothH = 4,
}

/// One 2D UI draw command in top-left physical window coordinates.
#[derive(Clone, Copy, Debug)]
pub enum UiCmd {
    /// Sets the scissor clip rectangle `[x, y, w, h]` in top-left physical pixels.
    Clip([i32; 4]),
    /// Resets the scissor clip rectangle to the full viewport.
    Unclip,
    /// Filled or outlined rectangle with optional rounded corners, 45-degree chamfered corners,
    /// and solid / linear / smoothstep gradient fill.
    Rect {
        /// Bounds `[x, y, w, h]`.
        rect: [f32; 4],
        /// Corner radius in pixels (`0.0` for sharp corners).
        radius: f32,
        /// 45-degree corner chamfer cut in pixels (`0.0` for non-chamfered).
        chamfer: f32,
        /// Outline width in pixels (`0.0` for filled shape).
        stroke: f32,
        /// Primary (or top/left) straight RGBA color.
        color0: [u8; 4],
        /// Secondary (bottom/right) straight RGBA color for gradients/fades.
        color1: [u8; 4],
        /// Fill interpolation mode.
        grad: UiGrad,
    },
    /// Smooth quadratic radial glow centered at `center` with falloff to `radius`.
    RadialGlow {
        /// Center `(cx, cy)` in pixels.
        center: [f32; 2],
        /// Outer falloff radius in pixels.
        radius: f32,
        /// Straight RGBA peak color.
        color: [u8; 4],
    },
    /// Smooth SDF drop shadow cast beneath `rect`.
    Shadow {
        /// Casting box `[x, y, w, h]`.
        rect: [f32; 4],
        /// Corner radius of the casting box.
        radius: f32,
        /// Blur spread in pixels.
        spread: f32,
        /// Vertical offset in pixels.
        offset_y: f32,
        /// Shadow RGBA color.
        color: [u8; 4],
    },
    /// Procedural 1-pixel technical dot grid inside `rect`.
    DotGrid {
        /// Bounds `[x, y, w, h]`.
        rect: [f32; 4],
        /// Grid spacing in pixels.
        spacing: f32,
        /// Dot RGBA color.
        color: [u8; 4],
    },
    /// Textured quad sampling GPU texture `tex_id`, with optional rounded-corner clip and tint.
    Image {
        /// Destination bounds `[x, y, w, h]`.
        rect: [f32; 4],
        /// Normalized texture coordinates `[u0, v0, u1, v1]`.
        uv: [f32; 4],
        /// Rounded-corner clip radius in pixels (`0.0` for unrounded).
        radius: f32,
        /// Straight RGBA tint (`[255, 255, 255, alpha]` for images; text color for alpha masks).
        tint: [u8; 4],
        /// Texture ID uploaded via [`UiTextureUpload`].
        tex_id: u64,
        /// `true` for single-channel [`UiTextureFormat::Alpha8`] glyph masks.
        mask: bool,
        /// Optional per-edge alpha feather fractions `[left, right, top, bottom]` (`0.0..=1.0`),
        /// melting the image smoothly to `alpha = 0` at each specified edge with zero scrim seam.
        fade: [f32; 4],
    },
}

/// One complete GPU UI frame recorded by a [`crate::shell::View`].
#[derive(Debug, Default)]
pub struct UiFrame {
    /// Viewport size `(width, height)` in physical pixels.
    pub size: (u32, u32),
    /// Monotonic GPU context epoch; increments whenever a new GPU context is created so views
    /// know when cached texture IDs need to be re-uploaded.
    pub epoch: u64,
    /// Clear color `[r, g, b, a]` applied before commands execute.
    pub clear: [u8; 4],
    /// Texture uploads to apply before drawing `commands`.
    pub uploads: Vec<UiTextureUpload>,
    /// Texture IDs no longer referenced by the view that can be freed from VRAM.
    pub releases: Vec<u64>,
    /// Ordered 2D draw commands for the frame.
    pub commands: Vec<UiCmd>,
}

impl UiFrame {
    /// Prepares this frame buffer for recording a new frame at `size` and GPU context `epoch`,
    /// retaining allocated command capacity to avoid per-frame heap churn.
    pub fn begin(&mut self, size: (u32, u32), epoch: u64) {
        self.size = size;
        self.epoch = epoch;
        self.clear = [0, 0, 0, 255];
        self.uploads.clear();
        self.releases.clear();
        self.commands.clear();
    }
}

/// Returns `true` when the user explicitly requested CPU-only software UI (`--cpu`,
/// `EMUFORGE_SOFTWARE_UI=1`, or `EMUFORGE_NO_GL=1`).
#[must_use]
pub fn env_forces_software_ui() -> bool {
    if is_software_only() {
        return true;
    }
    let flag = |name: &str| {
        std::env::var(name)
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
    };
    flag("EMUFORGE_SOFTWARE_UI") || flag("EMUFORGE_NO_GL")
}

/// Returns `true` when an OpenGL/Vulkan renderer string identifies a CPU software rasterizer
/// (`llvmpipe`, `softpipe`, `swrast`, `SwiftShader`, `Microsoft Basic Render Driver`, etc.).
#[must_use]
pub fn is_software_renderer(renderer: &str) -> bool {
    let r = renderer.to_ascii_lowercase();
    r.contains("llvmpipe")
        || r.contains("softpipe")
        || r.contains("swrast")
        || r.contains("swiftshader")
        || r.contains("lavapipe")
        || r.contains("microsoft basic render")
        || r.contains("gdi generic")
        || r.contains("mesa offscreen")
}

/// GPU-ready packed instance layout shared by both OpenGL (`video.rs`) and Metal (`video_metal.rs`).
#[cfg_attr(target_family = "wasm", allow(dead_code))]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct GpuInstance {
    /// Destination quad `[x, y, w, h]` in top-left physical pixels.
    pub rect: [f32; 4],
    /// UV rect `[u0, v0, u1, v1]` (or inner shadow box `[cx, cy, hx, hy]`).
    pub uv: [f32; 4],
    /// Straight RGBA color 0 (`0.0..=1.0`).
    pub color0: [f32; 4],
    /// Straight RGBA color 1 (`0.0..=1.0`).
    pub color1: [f32; 4],
    /// `[radius_or_spacing, stroke_or_spread, chamfer_or_grad, kind]`.
    pub params: [f32; 4],
}

/// Packed instance kind constants matching the GLSL and MSL shaders.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) const KIND_RECT: f32 = 0.0;
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) const KIND_GLOW: f32 = 1.0;
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) const KIND_SHADOW: f32 = 2.0;
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) const KIND_DOT_GRID: f32 = 3.0;
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) const KIND_IMAGE: f32 = 4.0;
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) const KIND_GLYPH: f32 = 5.0;

#[cfg_attr(target_family = "wasm", allow(dead_code))]
#[inline]
pub(crate) fn rgba_f32(c: [u8; 4]) -> [f32; 4] {
    [
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        f32::from(c[3]) / 255.0,
    ]
}

/// Converts a non-clip [`UiCmd`] into a packed [`GpuInstance`] and optional bound texture ID.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) fn pack_cmd(cmd: UiCmd) -> Option<(GpuInstance, Option<u64>)> {
    match cmd {
        UiCmd::Clip(_) | UiCmd::Unclip => None,
        UiCmd::Rect { rect, radius, chamfer, stroke, color0, color1, grad } => {
            if rect[2] <= 0.0 || rect[3] <= 0.0 {
                return None;
            }
            // Encode `grad` in `uv[0]` and `chamfer` in `params[2]` cleanly without bit-packing.
            Some((
                GpuInstance {
                    rect,
                    uv: [f32::from(grad as u8), 0.0, 0.0, 0.0],
                    color0: rgba_f32(color0),
                    color1: rgba_f32(color1),
                    params: [radius, stroke, chamfer, KIND_RECT],
                },
                None,
            ))
        }
        UiCmd::RadialGlow { center, radius, color } => {
            if color[3] == 0 || radius <= 0.5 {
                return None;
            }
            Some((
                GpuInstance {
                    rect: [center[0] - radius, center[1] - radius, radius * 2.0, radius * 2.0],
                    uv: [0.0, 0.0, 1.0, 1.0],
                    color0: rgba_f32(color),
                    color1: [0.0; 4],
                    params: [radius, 0.0, 0.0, KIND_GLOW],
                },
                None,
            ))
        }
        UiCmd::Shadow { rect, radius, spread, offset_y, color } => {
            if color[3] == 0 || spread <= 0.0 || rect[2] <= 0.0 || rect[3] <= 0.0 {
                return None;
            }
            let pad = spread * 1.35;
            let outer =
                [rect[0] - pad, rect[1] + offset_y - pad, rect[2] + pad * 2.0, rect[3] + pad * 2.0];
            let inner_cx = rect[0] + rect[2] * 0.5;
            let inner_cy = rect[1] + offset_y + rect[3] * 0.5;
            let inner_hx = rect[2] * 0.5;
            let inner_hy = rect[3] * 0.5;
            Some((
                GpuInstance {
                    rect: outer,
                    uv: [inner_cx, inner_cy, inner_hx, inner_hy],
                    color0: rgba_f32(color),
                    color1: [0.0; 4],
                    params: [radius, spread, 0.0, KIND_SHADOW],
                },
                None,
            ))
        }
        UiCmd::DotGrid { rect, spacing, color } => {
            if color[3] == 0 || spacing < 4.0 || rect[2] <= 0.0 || rect[3] <= 0.0 {
                return None;
            }
            Some((
                GpuInstance {
                    rect,
                    uv: [0.0; 4],
                    color0: rgba_f32(color),
                    color1: [0.0; 4],
                    params: [spacing.round().max(4.0), 0.0, 0.0, KIND_DOT_GRID],
                },
                None,
            ))
        }
        UiCmd::Image { rect, uv, radius, tint, tex_id, mask, fade } => {
            if tint[3] == 0 || rect[2] <= 0.0 || rect[3] <= 0.0 {
                return None;
            }
            Some((
                GpuInstance {
                    rect,
                    uv,
                    color0: rgba_f32(tint),
                    color1: fade,
                    params: [radius, 0.0, 0.0, if mask { KIND_GLYPH } else { KIND_IMAGE }],
                },
                Some(tex_id),
            ))
        }
    }
}

/// Whether all of a quad is inside of a clip.
fn inside([x, y, w, h]: [f32; 4], [cx, cy, cw, ch]: [i32; 4]) -> bool {
    x >= cx as f32
        && y >= cy as f32
        && x + w <= cx.saturating_add(cw) as f32
        && y + h <= cy.saturating_add(ch) as f32
}

/// One draw call: a run of instances with the same clip and texture.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DrawBatch {
    pub start: i32,
    pub count: i32,
    pub tex_id: Option<u64>,
    pub clip: Option<[i32; 4]>,
}

/// **A frame as a GPU takes it**: an instance for each shape, and the draw calls.
#[derive(Debug, Default)]
pub struct UiBatches {
    pub(crate) instances: Vec<GpuInstance>,
    pub(crate) batches: Vec<DrawBatch>,
    words: Vec<i32>,
}

impl UiBatches {
    /// Batches a frame's commands by clip and texture. Shapes without a texture never sample one, so
    /// they join the batch before them, whatever its texture is. A clip that a shape is all inside of
    /// cuts nothing off it, so it needs no batch for itself.
    pub(crate) fn fill(&mut self, frame: &UiFrame) {
        self.instances.clear();
        self.batches.clear();
        let mut clip: Option<[i32; 4]> = None;
        for &cmd in &frame.commands {
            match cmd {
                UiCmd::Clip(c) => clip = Some(c),
                UiCmd::Unclip => clip = None,
                other => {
                    let Some((inst, tex_id)) = pack_cmd(other) else { continue };
                    let start = self.instances.len() as i32;
                    self.instances.push(inst);
                    let clip = clip.filter(|&clip| !inside(inst.rect, clip));
                    if let Some(last) = self.batches.last_mut()
                        && (last.clip == clip
                            || clip.is_none()
                                && last.clip.is_some_and(|clip| inside(inst.rect, clip)))
                        && (tex_id.is_none() || last.tex_id.is_none() || last.tex_id == tex_id)
                    {
                        if last.tex_id.is_none() {
                            last.tex_id = tex_id;
                        }
                        last.count += 1;
                    } else {
                        self.batches.push(DrawBatch { start, count: 1, tex_id, clip });
                    }
                }
            }
        }
    }

    /// **A frame for a page's WebGL**, as numbers of 32 bits. First come where the instances are (20
    /// floats each) and how many, the clear colour (`r`, `g`, `b`, `a`), and how many draw calls,
    /// uploads and releases follow:
    ///
    /// * a draw call: its first instance, how many, its texture or `-1`, and its clip (`x`, `y`, `w`,
    ///   `h` from the top left), whose width is `-1` without one;
    /// * an upload: the texture, whether it is a whole one, `x`, `y`, `w`, `h`, the bytes of a
    ///   pixel (4 or 1), and where its pixels are;
    /// * a release: the texture.
    ///
    /// What it points to is good until the frame is begun again.
    pub fn for_page(&mut self, frame: &UiFrame) -> &[i32] {
        self.fill(frame);
        let place = |at: *const u8| at as usize as u32 as i32;
        self.words.clear();
        self.words.extend([place(self.instances.as_ptr().cast()), self.instances.len() as i32]);
        self.words.extend(frame.clear.map(i32::from));
        let counts = [self.batches.len(), frame.uploads.len(), frame.releases.len()];
        self.words.extend(counts.map(|n| n as i32));
        for batch in &self.batches {
            self.words.extend([batch.start, batch.count, batch.tex_id.map_or(-1, |id| id as i32)]);
            self.words.extend(
                batch.clip.map_or([0, 0, -1, -1], |[x, y, w, h]| [x, y, w.max(0), h.max(0)]),
            );
        }
        for upload in &frame.uploads {
            let (whole, id, at, size, format, pixels) = match upload {
                UiTextureUpload::Full { id, width, height, format, pixels } => {
                    (1, id, [0, 0], [*width, *height], format, pixels)
                }
                UiTextureUpload::SubRect { id, x, y, width, height, format, pixels } => {
                    (0, id, [*x, *y], [*width, *height], format, pixels)
                }
            };
            let bytes = if *format == UiTextureFormat::Rgba8 { 4 } else { 1 };
            self.words.extend([*id as i32, whole]);
            self.words.extend(at.map(|n| n as i32));
            self.words.extend(size.map(|n| n as i32));
            self.words.extend([bytes, place(pixels.as_ptr())]);
        }
        self.words.extend(frame.releases.iter().map(|id| *id as i32));
        &self.words
    }
}

/// The vertex and the fragment shader for OpenGL ES 3, which WebGL 2 is. The attributes 0 to 4 are
/// the five parts of an instance, and the uniforms are `u_viewport` and `u_tex`.
pub fn shaders() -> [String; 2] {
    [UI_VERT, UI_FRAG].map(|code| {
        format!("#version 300 es\nprecision highp float;\nprecision highp int;\n{code}")
    })
}

/// Places a quad for each [`GpuInstance`]. It needs no vertices.
pub(crate) const UI_VERT: &str = "
layout(location = 0) in vec4 i_rect;
layout(location = 1) in vec4 i_uv;
layout(location = 2) in vec4 i_color0;
layout(location = 3) in vec4 i_color1;
layout(location = 4) in vec4 i_params;

uniform vec2 u_viewport;

out vec2 v_pos;
out vec2 v_local;
out vec2 v_t;
flat out vec4 v_rect;
flat out vec4 v_uv;
flat out vec4 v_color0;
flat out vec4 v_color1;
flat out vec4 v_params;

void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    vec2 local = corner * i_rect.zw;
    vec2 pos = i_rect.xy + local;
    vec2 ndc = vec2(pos.x / u_viewport.x * 2.0 - 1.0, 1.0 - pos.y / u_viewport.y * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
    v_pos = pos;
    v_local = local;
    v_t = corner;
    v_rect = i_rect;
    v_uv = i_uv;
    v_color0 = i_color0;
    v_color1 = i_color1;
    v_params = i_params;
}
";

/// Draws every kind of instance.
pub(crate) const UI_FRAG: &str = "
in vec2 v_pos;
in vec2 v_local;
in vec2 v_t;
flat in vec4 v_rect;
flat in vec4 v_uv;
flat in vec4 v_color0;
flat in vec4 v_color1;
flat in vec4 v_params;

uniform sampler2D u_tex;

out vec4 o_color;

float rounded_sdf(vec2 p, vec2 half_sz, float radius) {
    float r = min(radius, min(half_sz.x, half_sz.y));
    vec2 q = abs(p) - (half_sz - vec2(r));
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    int kind = int(v_params.w + 0.5);
    if (kind == 0) {
        // Rounded / chamfered filled or outlined rectangle with optional gradient/fade.
        vec2 half_sz = v_rect.zw * 0.5;
        vec2 p = v_local - half_sz;
        float radius = v_params.x;
        float stroke = v_params.y;
        float chamfer = v_params.z;
        float d;
        if (chamfer > 0.5) {
            float c = min(chamfer, min(half_sz.x, half_sz.y) * 0.9);
            float d_box = max(abs(p.x) - half_sz.x, abs(p.y) - half_sz.y);
            float d_diag = (abs(p.x) + abs(p.y) - (half_sz.x + half_sz.y - c)) * 0.70710678;
            d = max(d_box, d_diag);
        } else if (radius > 0.5) {
            d = rounded_sdf(p, half_sz, radius);
        } else {
            d = max(abs(p.x) - half_sz.x, abs(p.y) - half_sz.y);
        }
        float cov = clamp(0.5 - d, 0.0, 1.0);
        if (stroke > 0.0) {
            float inner = clamp(0.5 - (d + stroke), 0.0, 1.0);
            cov = max(cov - inner, 0.0);
        }
        if (cov <= 0.001) discard;
        int grad = int(v_uv.x + 0.5);
        vec4 col = v_color0;
        if (grad == 1) {
            col = mix(v_color0, v_color1, clamp(v_t.y, 0.0, 1.0));
        } else if (grad == 2) {
            col = mix(v_color0, v_color1, clamp(v_t.x, 0.0, 1.0));
        } else if (grad == 3) {
            col = mix(v_color0, v_color1, smoothstep(0.0, 1.0, clamp(v_t.y, 0.0, 1.0)));
        } else if (grad == 4) {
            col = mix(v_color0, v_color1, smoothstep(0.0, 1.0, clamp(v_t.x, 0.0, 1.0)));
        }
        o_color = vec4(col.rgb, col.a * cov);
    } else if (kind == 1) {
        // Radial spotlight glow.
        vec2 n = v_t * 2.0 - 1.0;
        float d2 = dot(n, n);
        if (d2 >= 1.0) discard;
        float inv = 1.0 - d2;
        o_color = vec4(v_color0.rgb, v_color0.a * inv * inv);
    } else if (kind == 2) {
        // Soft SDF drop shadow.
        vec2 p = v_pos - v_uv.xy;
        vec2 half_sz = v_uv.zw;
        float d = rounded_sdf(p, half_sz, v_params.x);
        float spread = max(v_params.y, 1.0);
        float t = clamp(1.0 - max(d, 0.0) / spread, 0.0, 1.0);
        float a = v_color0.a * t * t * 0.68;
        if (a <= 0.002) discard;
        o_color = vec4(v_color0.rgb, a);
    } else if (kind == 3) {
        // Procedural technical dot grid.
        float sp = max(v_params.x, 4.0);
        vec2 m = mod(floor(v_pos), sp);
        if (m.x >= 1.0 || m.y >= 1.0) discard;
        o_color = v_color0;
    } else if (kind == 4) {
        // Textured RGBA image with optional rounded-corner clip and per-edge alpha feathering.
        vec2 uv = mix(v_uv.xy, v_uv.zw, v_t);
        vec4 s = texture(u_tex, uv);
        float cov = 1.0;
        if (v_params.x > 0.5) {
            vec2 half_sz = v_rect.zw * 0.5;
            float d = rounded_sdf(v_local - half_sz, half_sz, v_params.x);
            cov = clamp(0.5 - d, 0.0, 1.0);
        }
        if (v_color1.x > 0.001) cov *= smoothstep(0.0, v_color1.x, v_t.x);
        if (v_color1.y > 0.001) cov *= smoothstep(0.0, v_color1.y, 1.0 - v_t.x);
        if (v_color1.z > 0.001) cov *= smoothstep(0.0, v_color1.z, v_t.y);
        if (v_color1.w > 0.001) cov *= smoothstep(0.0, v_color1.w, 1.0 - v_t.y);
        if (cov <= 0.001) discard;
        o_color = vec4(s.rgb * v_color0.rgb, s.a * v_color0.a * cov);
    } else {
        // Single-channel R8 font glyph atlas mask.
        vec2 uv = mix(v_uv.xy, v_uv.zw, v_t);
        float mask = texture(u_tex, uv).r;
        if (mask <= 0.002) discard;
        o_color = vec4(v_color0.rgb, v_color0.a * mask);
    }
}
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_software_gl_renderers() {
        assert!(is_software_renderer("llvmpipe (LLVM 19.1.1, 256 bits)"));
        assert!(is_software_renderer("softpipe"));
        assert!(is_software_renderer("Mesa DRI Intel? No: swrast"));
        assert!(is_software_renderer("Google SwiftShader"));
        assert!(is_software_renderer("Microsoft Basic Render Driver"));
        assert!(!is_software_renderer("AMD Radeon RX 7900 XTX (radeonsi, navi31)"));
        assert!(!is_software_renderer("NVIDIA GeForce RTX 4090/PCIe/SSE2"));
        assert!(!is_software_renderer("Apple M3"));
    }

    #[test]
    fn pack_cmd_maps_primitives_cleanly() {
        let (inst, tex) = pack_cmd(UiCmd::Rect {
            rect: [10.0, 20.0, 100.0, 40.0],
            radius: 8.0,
            chamfer: 0.0,
            stroke: 2.0,
            color0: [255, 128, 0, 255],
            color1: [0, 0, 0, 255],
            grad: UiGrad::LinearV,
        })
        .expect("rect");
        assert!(tex.is_none());
        assert_eq!(inst.params[3], KIND_RECT);
        assert_eq!(inst.uv[0], 1.0);

        let (g, gtex) = pack_cmd(UiCmd::Image {
            rect: [0.0, 0.0, 12.0, 16.0],
            uv: [0.0, 0.0, 0.1, 0.1],
            radius: 0.0,
            tint: [255, 255, 255, 255],
            tex_id: 1,
            mask: true,
            fade: [0.0; 4],
        })
        .expect("glyph");
        assert_eq!(gtex, Some(1));
        assert_eq!(g.params[3], KIND_GLYPH);
    }

    #[test]
    fn a_clip_that_cuts_nothing_off_is_no_draw_call() {
        let rect = |x, w| UiCmd::Rect {
            rect: [x, 0.0, w, 5.0],
            radius: 0.0,
            chamfer: 0.0,
            stroke: 0.0,
            color0: [255; 4],
            color1: [255; 4],
            grad: UiGrad::Solid,
        };
        let mut frame = UiFrame::default();
        frame.begin((64, 64), 1);
        frame.commands.extend([
            rect(0.0, 64.0),
            UiCmd::Clip([10, 0, 20, 10]),
            rect(10.0, 20.0),
            // This one is cut, and the next ones are inside of its clip too, but for the last.
            rect(5.0, 20.0),
            rect(12.0, 3.0),
            UiCmd::Unclip,
            rect(12.0, 4.0),
            rect(0.0, 4.0),
        ]);
        let mut batches = UiBatches::default();
        batches.fill(&frame);
        let calls: Vec<_> = batches.batches.iter().map(|b| (b.start, b.count, b.clip)).collect();
        assert_eq!(calls, [(0, 2, None), (2, 3, Some([10, 0, 20, 10])), (5, 1, None)]);
    }

    #[test]
    fn a_page_gets_the_draw_calls_and_the_textures() {
        let rect = |x| UiCmd::Rect {
            rect: [x, 0.0, 5.0, 5.0],
            radius: 0.0,
            chamfer: 0.0,
            stroke: 0.0,
            color0: [255; 4],
            color1: [255; 4],
            grad: UiGrad::Solid,
        };
        let image = |tex_id| UiCmd::Image {
            rect: [0.0, 0.0, 5.0, 5.0],
            uv: [0.0, 0.0, 1.0, 1.0],
            radius: 0.0,
            tint: [255; 4],
            tex_id,
            mask: false,
            fade: [0.0; 4],
        };
        let mut frame = UiFrame::default();
        frame.begin((64, 64), 1);
        frame.clear = [1, 2, 3, 4];
        let format = UiTextureFormat::Alpha8;
        frame.uploads.push(UiTextureUpload::SubRect {
            id: 7,
            x: 1,
            y: 2,
            width: 3,
            height: 1,
            format,
            pixels: vec![9; 3],
        });
        frame.releases.push(8);
        frame.commands.extend([
            rect(0.0),
            image(7),
            rect(9.0),
            UiCmd::Clip([1, 2, 3, -4]),
            image(6),
        ]);
        let mut batches = UiBatches::default();
        let words = batches.for_page(&frame).to_vec();
        assert_eq!(words[1..9], [4, 1, 2, 3, 4, 2, 1, 1]);
        assert_eq!(words[9..16], [0, 3, 7, 0, 0, -1, -1], "the shapes join the image's draw call");
        assert_eq!(words[16..23], [3, 1, 6, 1, 2, 3, 0]);
        assert_eq!(words[23..30], [7, 0, 1, 2, 3, 1, 1]);
        assert_eq!(words[31..], [8]);
        assert_eq!(size_of::<GpuInstance>(), 20 * 4, "20 floats");
    }
}
