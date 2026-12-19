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
}
