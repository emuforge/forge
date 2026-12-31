//! **2D mini-frontend canvas and text renderer**, supporting both GPU display lists
//! ([`crate::ui_gpu::UiFrame`]) and pure-CPU RGBA software blitting.
//!
//! Uses Noto Sans, Noto Sans Mono, Noto Sans CJK Subset, Phosphor Icons, and PromptFont via
//! `ab_glyph` with process-wide `OnceLock` font sharing and bounded glyph caches.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use ab_glyph::{Font, FontRef, GlyphId, PxScale, ScaleFont};

use crate::ui_gpu::{UiCmd, UiFrame, UiGrad, UiTextureFormat, UiTextureUpload};

static NEXT_TEX_ID: AtomicU64 = AtomicU64::new(10_000);

fn next_tex_id() -> u64 {
    NEXT_TEX_ID.fetch_add(1, Ordering::Relaxed)
}

/// Straight RGBA colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    /// Opaque colour from `0xRRGGBB`.
    #[must_use]
    pub const fn hex(rgb: u32) -> Self {
        Self((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255)
    }

    /// Same RGB with a new alpha (`0..=255`).
    #[must_use]
    pub const fn alpha(self, a: u8) -> Self {
        Self(self.0, self.1, self.2, a)
    }

    #[inline]
    const fn arr(self) -> [u8; 4] {
        [self.0, self.1, self.2, self.3]
    }
}

/// Rectangle in top-left physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl Rect {
    /// Constructs a rectangle.
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Whether point `(px, py)` falls inside this rectangle.
    #[must_use]
    pub fn has(self, (px, py): (f32, f32)) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    /// Insets this rectangle equally on all sides.
    #[must_use]
    pub fn inset(self, by: f32) -> Self {
        Self::new(
            self.x + by,
            self.y + by,
            (self.w - by * 2.0).max(0.0),
            (self.h - by * 2.0).max(0.0),
        )
    }

    #[inline]
    const fn arr(self) -> [f32; 4] {
        [self.x, self.y, self.w, self.h]
    }
}

/// Decoded RGBA8 image (for savestate thumbnails and touch layout previews).
#[derive(Clone, Debug)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel bytes.
    pub pixels: Arc<[u8]>,
    /// Stable GPU texture identifier.
    tex_id: u64,
    /// GPU epoch on which this texture was last uploaded.
    uploaded_epoch: Arc<AtomicU64>,
}

impl Image {
    /// Wraps raw RGBA8 pixels.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        let expected =
            (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4))?;
        if width == 0 || height == 0 || pixels.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            pixels: Arc::from(pixels),
            tex_id: next_tex_id(),
            uploaded_epoch: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Decodes a PNG byte slice into an RGBA8 [`Image`].
    #[must_use]
    pub fn from_png(bytes: &[u8]) -> Option<Self> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0u8; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        let raw = &buf[..info.buffer_size()];
        let cap = (info.width as usize)
            .checked_mul(info.height as usize)
            .and_then(|n| n.checked_mul(4))?;
        let rgba = match info.color_type {
            png::ColorType::Rgba => raw.to_vec(),
            png::ColorType::Rgb => {
                let mut out = Vec::with_capacity(cap);
                for px in raw.as_chunks::<3>().0 {
                    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                out
            }
            png::ColorType::GrayscaleAlpha => {
                let mut out = Vec::with_capacity(cap);
                for px in raw.as_chunks::<2>().0 {
                    out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity(cap);
                for &g in raw {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            png::ColorType::Indexed => return None,
        };
        Self::from_rgba(info.width, info.height, rgba)
    }

    /// Marks this image as needing re-upload on the next GPU frame (e.g. after updating bytes).
    pub fn mark_dirty(&self) {
        self.uploaded_epoch.store(0, Ordering::Relaxed);
    }

    /// Returns this image's stable GPU texture ID.
    #[must_use]
    pub fn tex_id(&self) -> u64 {
        self.tex_id
    }
}

/// Font face selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Face {
    /// Body text (Noto Sans Regular).
    Regular,
    /// Headings and emphasized labels (Noto Sans Bold).
    Bold,
    /// Numeric values, badges, and codes (Noto Sans Mono Regular).
    Mono,
    /// Phosphor UI icon glyphs.
    Icons,
    /// PromptFont gamepad/keyboard prompt glyphs.
    Prompts,
}

enum Target<'a> {
    Cpu { pixels: &'a mut [u8], size: (u32, u32) },
    Gpu { frame: &'a mut UiFrame },
}

/// 2D drawing canvas targeting either a CPU RGBA buffer or a GPU [`UiFrame`].
pub struct Canvas<'a> {
    target: Target<'a>,
    clip: [i32; 4],
    size: (u32, u32),
}

impl<'a> Canvas<'a> {
    /// Creates a CPU-backed RGBA canvas.
    #[must_use]
    pub fn new(pixels: &'a mut [u8], size: (u32, u32)) -> Self {
        Self {
            target: Target::Cpu { pixels, size },
            clip: [0, 0, size.0 as i32, size.1 as i32],
            size,
        }
    }

    /// Creates a GPU display-list recording canvas.
    #[must_use]
    pub fn recording(frame: &'a mut UiFrame) -> Self {
        let size = frame.size;
        Self { target: Target::Gpu { frame }, clip: [0, 0, size.0 as i32, size.1 as i32], size }
    }

    /// Whether this canvas is recording GPU commands.
    #[must_use]
    pub fn is_gpu(&self) -> bool {
        matches!(self.target, Target::Gpu { .. })
    }

    /// Canvas dimensions in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Sets the active clip rectangle.
    pub fn clip(&mut self, rect: Rect) {
        let x0 = (rect.x.floor() as i32).clamp(0, self.size.0 as i32);
        let y0 = (rect.y.floor() as i32).clamp(0, self.size.1 as i32);
        let x1 = ((rect.x + rect.w).ceil() as i32).clamp(x0, self.size.0 as i32);
        let y1 = ((rect.y + rect.h).ceil() as i32).clamp(y0, self.size.1 as i32);
        self.clip = [x0, y0, x1 - x0, y1 - y0];
        if let Target::Gpu { frame } = &mut self.target {
            frame.commands.push(UiCmd::Clip(self.clip));
        }
    }

    /// Resets clipping to the full canvas.
    pub fn unclip(&mut self) {
        self.clip = [0, 0, self.size.0 as i32, self.size.1 as i32];
        if let Target::Gpu { frame } = &mut self.target {
            frame.commands.push(UiCmd::Unclip);
        }
    }

    /// Fills a sharp rectangle.
    pub fn fill(&mut self, rect: Rect, color: Rgba) {
        if color.3 == 0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        match &mut self.target {
            Target::Gpu { frame } => {
                frame.commands.push(UiCmd::Rect {
                    rect: rect.arr(),
                    radius: 0.0,
                    chamfer: 0.0,
                    stroke: 0.0,
                    color0: color.arr(),
                    color1: color.arr(),
                    grad: UiGrad::Solid,
                });
            }
            Target::Cpu { pixels, size } => {
                let (x0, y0, x1, y1) = clipped_bounds(rect, self.clip);
                let stride = size.0 as usize * 4;
                for y in y0..y1 {
                    let row = y as usize * stride;
                    blend_span(pixels, row + x0 as usize * 4, (x1 - x0) as usize, color);
                }
            }
        }
    }

    /// Fills a rounded rectangle.
    pub fn rounded(&mut self, rect: Rect, radius: f32, color: Rgba) {
        if color.3 == 0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0);
        if r <= 0.5 {
            self.fill(rect, color);
            return;
        }
        match &mut self.target {
            Target::Gpu { frame } => {
                frame.commands.push(UiCmd::Rect {
                    rect: rect.arr(),
                    radius: r,
                    chamfer: 0.0,
                    stroke: 0.0,
                    color0: color.arr(),
                    color1: color.arr(),
                    grad: UiGrad::Solid,
                });
            }
            Target::Cpu { pixels, size } => {
                let (x0, y0, x1, y1) = clipped_bounds(rect, self.clip);
                let stride = size.0 as usize * 4;
                let left = rect.x + r;
                let right = rect.x + rect.w - r;
                let top = rect.y + r;
                let bottom = rect.y + rect.h - r;
                let mid_x0 = (left.ceil() as i32).clamp(x0, x1);
                let mid_x1 = (right.floor() as i32).clamp(mid_x0, x1);
                for y in y0..y1 {
                    let py = y as f32 + 0.5;
                    let row = y as usize * stride;
                    if py >= top && py <= bottom {
                        blend_span(pixels, row + x0 as usize * 4, (x1 - x0) as usize, color);
                        continue;
                    }
                    let dy = if py < top { top - py } else { py - bottom };
                    for x in x0..mid_x0 {
                        let px = x as f32 + 0.5;
                        let dx = left - px;
                        let cov = (r + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                        if cov > 0.0 {
                            let a = ((f32::from(color.3) * cov).round() as u8).max(1);
                            blend_px(
                                pixels,
                                row + x as usize * 4,
                                Rgba(color.0, color.1, color.2, a),
                            );
                        }
                    }
                    if mid_x1 > mid_x0 {
                        blend_span(
                            pixels,
                            row + mid_x0 as usize * 4,
                            (mid_x1 - mid_x0) as usize,
                            color,
                        );
                    }
                    for x in mid_x1..x1 {
                        let px = x as f32 + 0.5;
                        let dx = px - right;
                        let cov = (r + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                        if cov > 0.0 {
                            let a = ((f32::from(color.3) * cov).round() as u8).max(1);
                            blend_px(
                                pixels,
                                row + x as usize * 4,
                                Rgba(color.0, color.1, color.2, a),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Draws a rounded outline stroke.
    pub fn outline(&mut self, rect: Rect, radius: f32, stroke: f32, color: Rgba) {
        if color.3 == 0 || stroke <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0);
        match &mut self.target {
            Target::Gpu { frame } => {
                frame.commands.push(UiCmd::Rect {
                    rect: rect.arr(),
                    radius: r,
                    chamfer: 0.0,
                    stroke,
                    color0: color.arr(),
                    color1: color.arr(),
                    grad: UiGrad::Solid,
                });
            }
            Target::Cpu { pixels, size } => {
                let (x0, y0, x1, y1) = clipped_bounds(rect, self.clip);
                if x0 >= x1 || y0 >= y1 {
                    return;
                }
                let stride = size.0 as usize * 4;
                let hx = rect.w * 0.5;
                let hy = rect.h * 0.5;
                let cx = rect.x + hx;
                let cy = rect.y + hy;

                // Interior band where neither corner SDF nor border stroke touches any pixel.
                let band = (r.max(stroke) + 1.5).ceil();
                let top_end = ((rect.y + band) as i32).clamp(y0, y1);
                let bot_start = ((rect.y + rect.h - band) as i32).clamp(top_end, y1);
                let side_w = (stroke + 1.5).ceil();
                let left_end = ((rect.x + side_w) as i32).clamp(x0, x1);
                let right_start = ((rect.x + rect.w - side_w) as i32).clamp(left_end, x1);
                let corner_l = ((rect.x + band) as i32).clamp(x0, x1);
                let corner_r = ((rect.x + rect.w - band) as i32).clamp(corner_l, x1);
                let top_stroke_end = ((rect.y + side_w) as i32).clamp(y0, top_end);
                let bot_stroke_start = ((rect.y + rect.h - side_w) as i32).clamp(bot_start, y1);

                let eval_px = |pixels: &mut [u8], row: usize, x: i32, py: f32| {
                    let px = x as f32 + 0.5;
                    let qx = (px - cx).abs() - (hx - r);
                    let qy = (py - cy).abs() - (hy - r);
                    let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    if dist <= 0.5 && dist >= -(stroke + 0.5) {
                        let outer = (0.5 - dist).clamp(0.0, 1.0);
                        let inner = (dist + stroke + 0.5).clamp(0.0, 1.0);
                        let cov = outer.min(inner);
                        if cov > 0.0 {
                            let a = (f32::from(color.3) * cov).round() as u8;
                            if a > 0 {
                                blend_px(
                                    pixels,
                                    row + x as usize * 4,
                                    Rgba(color.0, color.1, color.2, a),
                                );
                            }
                        }
                    }
                };

                // Top band: corners + straight top border edge (skip empty interior under top edge).
                for y in y0..top_end {
                    let py = y as f32 + 0.5;
                    let row = y as usize * stride;
                    for x in x0..corner_l {
                        eval_px(pixels, row, x, py);
                    }
                    if y < top_stroke_end && corner_r > corner_l {
                        let dy = py - rect.y;
                        let cov =
                            (dy + 0.5).clamp(0.0, 1.0).min((stroke - dy + 0.5).clamp(0.0, 1.0));
                        let a = (f32::from(color.3) * cov).round() as u8;
                        if a > 0 {
                            blend_span(
                                pixels,
                                row + corner_l as usize * 4,
                                (corner_r - corner_l) as usize,
                                Rgba(color.0, color.1, color.2, a),
                            );
                        }
                    }
                    for x in corner_r..x1 {
                        eval_px(pixels, row, x, py);
                    }
                }

                // Middle band: left and right vertical edges only (skip 100% of the interior!).
                for y in top_end..bot_start {
                    let py = y as f32 + 0.5;
                    let row = y as usize * stride;
                    for x in x0..left_end {
                        eval_px(pixels, row, x, py);
                    }
                    for x in right_start..x1 {
                        eval_px(pixels, row, x, py);
                    }
                }

                // Bottom band: corners + straight bottom border edge.
                for y in bot_start..y1 {
                    let py = y as f32 + 0.5;
                    let row = y as usize * stride;
                    for x in x0..corner_l {
                        eval_px(pixels, row, x, py);
                    }
                    if y >= bot_stroke_start && corner_r > corner_l {
                        let dy = (rect.y + rect.h) - py;
                        let cov =
                            (dy + 0.5).clamp(0.0, 1.0).min((stroke - dy + 0.5).clamp(0.0, 1.0));
                        let a = (f32::from(color.3) * cov).round() as u8;
                        if a > 0 {
                            blend_span(
                                pixels,
                                row + corner_l as usize * 4,
                                (corner_r - corner_l) as usize,
                                Rgba(color.0, color.1, color.2, a),
                            );
                        }
                    }
                    for x in corner_r..x1 {
                        eval_px(pixels, row, x, py);
                    }
                }
            }
        }
    }

    /// Draws an [`Image`] scaled into `rect` with optional rounded corners.
    pub fn image(&mut self, rect: Rect, img: &Image, radius: f32) {
        if rect.w <= 0.0 || rect.h <= 0.0 || img.width == 0 || img.height == 0 {
            return;
        }
        let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0);
        match &mut self.target {
            Target::Gpu { frame } => {
                let epoch = frame.epoch.max(1);
                if img.uploaded_epoch.load(Ordering::Relaxed) != epoch {
                    frame.uploads.push(UiTextureUpload::Full {
                        id: img.tex_id,
                        width: img.width,
                        height: img.height,
                        format: UiTextureFormat::Rgba8,
                        pixels: img.pixels.to_vec(),
                    });
                    img.uploaded_epoch.store(epoch, Ordering::Relaxed);
                }
                frame.commands.push(UiCmd::Image {
                    rect: rect.arr(),
                    uv: [0.0, 0.0, 1.0, 1.0],
                    radius: r,
                    tint: [255, 255, 255, 255],
                    tex_id: img.tex_id,
                    mask: false,
                    fade: [0.0; 4],
                });
            }
            Target::Cpu { pixels, size } => {
                let (x0, y0, x1, y1) = clipped_bounds(rect, self.clip);
                let stride = size.0 as usize * 4;
                let sx_step = img.width as f32 / rect.w;
                let sy_step = img.height as f32 / rect.h;
                let left = rect.x + r;
                let right = rect.x + rect.w - r;
                let top = rect.y + r;
                let bottom = rect.y + rect.h - r;
                for y in y0..y1 {
                    let py = y as f32 + 0.5;
                    let sy = (((py - rect.y) * sy_step) as u32).min(img.height - 1);
                    let src_row = sy as usize * img.width as usize * 4;
                    let dst_row = y as usize * stride;
                    let dy = if r > 0.5 && py < top {
                        top - py
                    } else if r > 0.5 && py > bottom {
                        py - bottom
                    } else {
                        0.0
                    };
                    for x in x0..x1 {
                        let px = x as f32 + 0.5;
                        let mut cov = 1.0f32;
                        if dy > 0.0 {
                            let dx = if px < left {
                                left - px
                            } else if px > right {
                                px - right
                            } else {
                                0.0
                            };
                            if dx > 0.0 {
                                cov = (r + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                                if cov <= 0.0 {
                                    continue;
                                }
                            }
                        }
                        let sx = (((px - rect.x) * sx_step) as u32).min(img.width - 1);
                        let si = src_row + sx as usize * 4;
                        let a = (f32::from(img.pixels[si + 3]) * cov).round() as u8;
                        if a > 0 {
                            blend_px(
                                pixels,
                                dst_row + x as usize * 4,
                                Rgba(img.pixels[si], img.pixels[si + 1], img.pixels[si + 2], a),
                            );
                        }
                    }
                }
            }
        }
    }
}

#[inline]
fn clipped_bounds(rect: Rect, clip: [i32; 4]) -> (i32, i32, i32, i32) {
    let cx1 = clip[0] + clip[2];
    let cy1 = clip[1] + clip[3];
    let x0 = (rect.x.floor() as i32).max(clip[0]);
    let y0 = (rect.y.floor() as i32).max(clip[1]);
    let x1 = ((rect.x + rect.w).ceil() as i32).min(cx1);
    let y1 = ((rect.y + rect.h).ceil() as i32).min(cy1);
    (x0, y0, x1.max(x0), y1.max(y0))
}

#[inline]
fn div255(v: u32) -> u8 {
    ((v + 1 + (v >> 8)) >> 8) as u8
}

#[inline]
fn blend_px(pixels: &mut [u8], idx: usize, c: Rgba) {
    if c.3 == 255 {
        pixels[idx] = c.0;
        pixels[idx + 1] = c.1;
        pixels[idx + 2] = c.2;
        pixels[idx + 3] = 255;
        return;
    }
    let da = u32::from(pixels[idx + 3]);
    if da == 0 {
        pixels[idx] = c.0;
        pixels[idx + 1] = c.1;
        pixels[idx + 2] = c.2;
        pixels[idx + 3] = c.3;
        return;
    }
    let sa = u32::from(c.3);
    let inv = 255 - sa;
    if da == 255 {
        pixels[idx] = div255(u32::from(c.0) * sa + u32::from(pixels[idx]) * inv);
        pixels[idx + 1] = div255(u32::from(c.1) * sa + u32::from(pixels[idx + 1]) * inv);
        pixels[idx + 2] = div255(u32::from(c.2) * sa + u32::from(pixels[idx + 2]) * inv);
    } else {
        let out_a = sa + ((da * inv + 127) / 255);
        if out_a == 0 {
            return;
        }
        let d_term = (da * inv) / 255;
        pixels[idx] = ((u32::from(c.0) * sa + u32::from(pixels[idx]) * d_term) / out_a) as u8;
        pixels[idx + 1] =
            ((u32::from(c.1) * sa + u32::from(pixels[idx + 1]) * d_term) / out_a) as u8;
        pixels[idx + 2] =
            ((u32::from(c.2) * sa + u32::from(pixels[idx + 2]) * d_term) / out_a) as u8;
        pixels[idx + 3] = out_a.min(255) as u8;
    }
}

#[inline]
fn blend_span(pixels: &mut [u8], start: usize, count: usize, c: Rgba) {
    if count == 0 {
        return;
    }
    if c.3 == 255 {
        let px = [c.0, c.1, c.2, 255];
        let slice = &mut pixels[start..start + count * 4];
        for chunk in slice.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&px);
        }
        return;
    }
    let slice = &mut pixels[start..start + count * 4];
    let sa = u32::from(c.3);
    let inv = 255 - sa;
    let sr = u32::from(c.0) * sa;
    let sg = u32::from(c.1) * sa;
    let sb = u32::from(c.2) * sa;
    for chunk in slice.as_chunks_mut::<4>().0 {
        let da = u32::from(chunk[3]);
        if da == 0 {
            chunk[0] = c.0;
            chunk[1] = c.1;
            chunk[2] = c.2;
            chunk[3] = c.3;
        } else if da == 255 {
            chunk[0] = div255(sr + u32::from(chunk[0]) * inv);
            chunk[1] = div255(sg + u32::from(chunk[1]) * inv);
            chunk[2] = div255(sb + u32::from(chunk[2]) * inv);
        } else {
            let out_a = (sa + ((da * inv + 127) / 255)).max(1);
            let d_term = (da * inv) / 255;
            chunk[0] = ((sr + u32::from(chunk[0]) * d_term) / out_a) as u8;
            chunk[1] = ((sg + u32::from(chunk[1]) * d_term) / out_a) as u8;
            chunk[2] = ((sb + u32::from(chunk[2]) * d_term) / out_a) as u8;
            chunk[3] = out_a.min(255) as u8;
        }
    }
}

struct SharedFonts {
    regular: FontRef<'static>,
    bold: FontRef<'static>,
    mono: FontRef<'static>,
    cjk: FontRef<'static>,
    icons: FontRef<'static>,
    prompts: FontRef<'static>,
}

static FONTS: OnceLock<SharedFonts> = OnceLock::new();

fn fonts() -> &'static SharedFonts {
    FONTS.get_or_init(|| SharedFonts {
        regular: FontRef::try_from_slice(include_bytes!("../../assets/fonts/NotoSans-Regular.ttf"))
            .expect("bundled NotoSans-Regular"),
        bold: FontRef::try_from_slice(include_bytes!("../../assets/fonts/NotoSans-Bold.ttf"))
            .expect("bundled NotoSans-Bold"),
        mono: FontRef::try_from_slice(include_bytes!(
            "../../assets/fonts/NotoSansMono-Regular.ttf"
        ))
        .expect("bundled NotoSansMono-Regular"),
        cjk: FontRef::try_from_slice(include_bytes!("../../assets/fonts/NotoSansCJK-Subset.otf"))
            .expect("bundled NotoSansCJK-Subset"),
        icons: FontRef::try_from_slice(include_bytes!("../../assets/fonts/Phosphor.ttf"))
            .expect("bundled Phosphor"),
        prompts: FontRef::try_from_slice(include_bytes!("../../assets/fonts/PromptFont.ttf"))
            .expect("bundled PromptFont"),
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    face: u8,
    size_q: u16,
    ch: char,
}

struct CpuGlyph {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    mask: Vec<u8>,
}

const ATLAS_SIZE: u32 = 1024;
const MAX_CPU_GLYPHS: usize = 2048;

#[derive(Clone, Copy)]
struct AtlasSlot {
    tex_id: u64,
    left: f32,
    top: f32,
    w: f32,
    h: f32,
    uv: [f32; 4],
}

struct GpuAtlas {
    tex_id: u64,
    epoch: u64,
    cursor_x: u32,
    cursor_y: u32,
    row_h: u32,
    entries: HashMap<GlyphKey, AtlasSlot>,
}

impl Default for GpuAtlas {
    fn default() -> Self {
        Self {
            tex_id: next_tex_id(),
            epoch: 0,
            cursor_x: 1,
            cursor_y: 1,
            row_h: 0,
            entries: HashMap::new(),
        }
    }
}

/// Text layout and rasterization cache shared across frames of [`crate::ingame::MiniMenu`].
#[derive(Default)]
pub struct Text {
    cpu: HashMap<GlyphKey, CpuGlyph>,
    gpu: GpuAtlas,
}

impl Text {
    /// Creates a fresh text cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn pick_font(face: Face, ch: char) -> (&'static FontRef<'static>, u8, GlyphId) {
        let f = fonts();
        let (primary, id) = match face {
            Face::Regular => (&f.regular, 0u8),
            Face::Bold => (&f.bold, 1u8),
            Face::Mono => (&f.mono, 2u8),
            Face::Icons => (&f.icons, 3u8),
            Face::Prompts => (&f.prompts, 4u8),
        };
        let gid = primary.glyph_id(ch);
        if gid.0 != 0 || matches!(face, Face::Icons | Face::Prompts) {
            return (primary, id, gid);
        }
        let cjk_gid = f.cjk.glyph_id(ch);
        if cjk_gid.0 != 0 {
            return (&f.cjk, 5u8, cjk_gid);
        }
        (primary, id, gid)
    }

    /// Measures the advance width of `text` at `size` px.
    #[must_use]
    pub fn width(&self, text: &str, size: f32, face: Face) -> f32 {
        let scale = PxScale::from(size.max(1.0));
        let mut x = 0.0f32;
        let mut prev: Option<(u8, GlyphId)> = None;
        for ch in text.chars() {
            let (font, fid, gid) = Self::pick_font(face, ch);
            let scaled = font.as_scaled(scale);
            if let Some((pf, pg)) = prev
                && pf == fid
            {
                x += scaled.kern(pg, gid);
            }
            x += scaled.h_advance(gid);
            prev = Some((fid, gid));
        }
        x
    }

    /// Truncates `text` with `".."` when wider than `max_w`, borrowing unchanged strings.
    #[must_use]
    pub fn fit<'a>(&self, text: &'a str, size: f32, face: Face, max_w: f32) -> Cow<'a, str> {
        if max_w <= 0.0 || self.width(text, size, face) <= max_w {
            return Cow::Borrowed(text);
        }
        let dots_w = self.width("..", size, face);
        let limit = (max_w - dots_w).max(0.0);
        let scale = PxScale::from(size.max(1.0));
        let mut w = 0.0f32;
        let mut end = 0usize;
        for (i, ch) in text.char_indices() {
            let (font, _, gid) = Self::pick_font(face, ch);
            let adv = font.as_scaled(scale).h_advance(gid);
            if w + adv > limit {
                break;
            }
            w += adv;
            end = i + ch.len_utf8();
        }
        let mut out = String::with_capacity(end + 2);
        out.push_str(text[..end].trim_end());
        out.push_str("..");
        Cow::Owned(out)
    }

    /// Draws `text` with baseline at `(x, y)`.
    pub fn draw(
        &mut self,
        canvas: &mut Canvas<'_>,
        (x, y): (f32, f32),
        text: &str,
        size: f32,
        face: Face,
        color: Rgba,
    ) {
        if text.is_empty() || color.3 == 0 {
            return;
        }
        let size = size.max(1.0);
        let size_q = (size * 2.0).round().clamp(2.0, 512.0) as u16;
        let scale = PxScale::from(f32::from(size_q) * 0.5);
        let mut pen_x = x;
        let mut prev: Option<(u8, GlyphId)> = None;

        for ch in text.chars() {
            let (font, fid, gid) = Self::pick_font(face, ch);
            let scaled = font.as_scaled(scale);
            if let Some((pf, pg)) = prev
                && pf == fid
            {
                pen_x += scaled.kern(pg, gid);
            }
            let adv = scaled.h_advance(gid);
            prev = Some((fid, gid));
            if ch.is_whitespace() {
                pen_x += adv;
                continue;
            }
            let key = GlyphKey { face: fid, size_q, ch };
            match &mut canvas.target {
                Target::Gpu { frame } => {
                    let epoch = frame.epoch.max(1);
                    if self.gpu.epoch != epoch {
                        self.gpu.epoch = epoch;
                        self.gpu.tex_id = next_tex_id();
                        self.gpu.cursor_x = 1;
                        self.gpu.cursor_y = 1;
                        self.gpu.row_h = 0;
                        self.gpu.entries.clear();
                        frame.uploads.push(UiTextureUpload::Full {
                            id: self.gpu.tex_id,
                            width: ATLAS_SIZE,
                            height: ATLAS_SIZE,
                            format: UiTextureFormat::Alpha8,
                            pixels: vec![0u8; (ATLAS_SIZE * ATLAS_SIZE) as usize],
                        });
                    }
                    let slot = if let Some(&s) = self.gpu.entries.get(&key) {
                        s
                    } else {
                        let Some(outlined) = font.outline_glyph(gid.with_scale(scale)) else {
                            pen_x += adv;
                            continue;
                        };
                        let bb = outlined.px_bounds();
                        let gw = (bb.width().ceil() as u32).max(1);
                        let gh = (bb.height().ceil() as u32).max(1);
                        let mut mask = vec![0u8; (gw * gh) as usize];
                        outlined.draw(|gx, gy, cov| {
                            if gx < gw && gy < gh {
                                mask[(gy * gw + gx) as usize] = (cov * 255.0).round() as u8;
                            }
                        });
                        if self.gpu.cursor_x + gw + 1 >= ATLAS_SIZE {
                            self.gpu.cursor_x = 1;
                            self.gpu.cursor_y += self.gpu.row_h + 1;
                            self.gpu.row_h = 0;
                        }
                        if self.gpu.cursor_y + gh + 1 >= ATLAS_SIZE {
                            // Rotate to a fresh atlas texture so in-flight frame commands keep valid UVs.
                            self.gpu.tex_id = next_tex_id();
                            self.gpu.cursor_x = 1;
                            self.gpu.cursor_y = 1;
                            self.gpu.row_h = 0;
                            self.gpu.entries.clear();
                            frame.uploads.push(UiTextureUpload::Full {
                                id: self.gpu.tex_id,
                                width: ATLAS_SIZE,
                                height: ATLAS_SIZE,
                                format: UiTextureFormat::Alpha8,
                                pixels: vec![0u8; (ATLAS_SIZE * ATLAS_SIZE) as usize],
                            });
                        }
                        let ax = self.gpu.cursor_x;
                        let ay = self.gpu.cursor_y;
                        self.gpu.cursor_x += gw + 1;
                        self.gpu.row_h = self.gpu.row_h.max(gh);
                        frame.uploads.push(UiTextureUpload::SubRect {
                            id: self.gpu.tex_id,
                            x: ax,
                            y: ay,
                            width: gw,
                            height: gh,
                            format: UiTextureFormat::Alpha8,
                            pixels: mask,
                        });
                        let inv = 1.0 / ATLAS_SIZE as f32;
                        let s = AtlasSlot {
                            tex_id: self.gpu.tex_id,
                            left: bb.min.x,
                            top: bb.min.y,
                            w: gw as f32,
                            h: gh as f32,
                            uv: [
                                ax as f32 * inv,
                                ay as f32 * inv,
                                (ax + gw) as f32 * inv,
                                (ay + gh) as f32 * inv,
                            ],
                        };
                        self.gpu.entries.insert(key, s);
                        s
                    };
                    frame.commands.push(UiCmd::Image {
                        rect: [(pen_x + slot.left).round(), (y + slot.top).round(), slot.w, slot.h],
                        uv: slot.uv,
                        radius: 0.0,
                        tint: color.arr(),
                        tex_id: slot.tex_id,
                        mask: true,
                        fade: [0.0; 4],
                    });
                }
                Target::Cpu { pixels, size: csize } => {
                    if self.cpu.len() >= MAX_CPU_GLYPHS {
                        self.cpu.clear();
                    }
                    let glyph = self.cpu.entry(key).or_insert_with(|| {
                        let Some(outlined) = font.outline_glyph(gid.with_scale(scale)) else {
                            return CpuGlyph {
                                left: 0,
                                top: 0,
                                width: 0,
                                height: 0,
                                mask: Vec::new(),
                            };
                        };
                        let bb = outlined.px_bounds();
                        let gw = (bb.width().ceil() as u32).max(1);
                        let gh = (bb.height().ceil() as u32).max(1);
                        let mut mask = vec![0u8; (gw * gh) as usize];
                        outlined.draw(|gx, gy, cov| {
                            if gx < gw && gy < gh {
                                mask[(gy * gw + gx) as usize] = (cov * 255.0).round() as u8;
                            }
                        });
                        CpuGlyph {
                            left: bb.min.x.floor() as i32,
                            top: bb.min.y.floor() as i32,
                            width: gw,
                            height: gh,
                            mask,
                        }
                    });
                    if glyph.width > 0 && glyph.height > 0 {
                        let gx0 = pen_x.round() as i32 + glyph.left;
                        let gy0 = y.round() as i32 + glyph.top;
                        let cx0 = canvas.clip[0];
                        let cy0 = canvas.clip[1];
                        let cx1 = cx0 + canvas.clip[2];
                        let cy1 = cy0 + canvas.clip[3];
                        let stride = csize.0 as usize * 4;
                        for row in 0..glyph.height as i32 {
                            let dy = gy0 + row;
                            if dy < cy0 || dy >= cy1 {
                                continue;
                            }
                            let mrow = row as usize * glyph.width as usize;
                            let drow = dy as usize * stride;
                            for col in 0..glyph.width as i32 {
                                let dx = gx0 + col;
                                if dx < cx0 || dx >= cx1 {
                                    continue;
                                }
                                let cov = glyph.mask[mrow + col as usize];
                                if cov == 0 {
                                    continue;
                                }
                                let a = div255(u32::from(color.3) * u32::from(cov));
                                if a > 0 {
                                    blend_px(
                                        pixels,
                                        drow + dx as usize * 4,
                                        Rgba(color.0, color.1, color.2, a),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            pen_x += adv;
        }
    }

    /// Draws `text` horizontally centered at `(cx, baseline_y)`.
    pub fn draw_centred(
        &mut self,
        canvas: &mut Canvas<'_>,
        (cx, y): (f32, f32),
        text: &str,
        size: f32,
        face: Face,
        color: Rgba,
    ) {
        let w = self.width(text, size, face);
        self.draw(canvas, (cx - w * 0.5, y), text, size, face, color);
    }
}
