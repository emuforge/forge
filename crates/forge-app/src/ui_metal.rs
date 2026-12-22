//! **A view's display list drawn by Metal**, as `ui_gl.rs` draws it with OpenGL: the same instances
//! and draw calls ([`UiBatches`]), and the same shader in Metal's language. It draws into any
//! texture: the window's, or that of a view's layer.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::Message;
use objc2::rc::Retained;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLDevice, MTLLibrary, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLResourceOptions, MTLSamplerMinMagFilter, MTLScissorRect, MTLTexture, MTLTextureUsage,
};

use crate::ui_gpu::{DrawBatch, GpuInstance, UiBatches, UiFrame, UiTextureFormat, UiTextureUpload};
use crate::video::{
    Buffer, Commands, Device, FRAMES, Pipeline, Queue, RenderEncoder, Sampler, Slot, Texture,
    options, pipeline, region, sampler, texture_with_copies, viewport,
};

/// `ui_gpu.rs`'s shaders, in the Metal Shading Language.
const SHADERS: &str = "
#include <metal_stdlib>
using namespace metal;

struct UiInstanceIn {
    float4 rect;
    float4 uv;
    float4 color0;
    float4 color1;
    float4 params;
};

struct UiOut {
    float4 position [[position]];
    float2 pos;
    float2 local;
    float2 t;
    float4 rect [[flat]];
    float4 uv [[flat]];
    float4 color0 [[flat]];
    float4 color1 [[flat]];
    float4 params [[flat]];
};

static float ui_rounded_sdf(float2 p, float2 half_sz, float radius) {
    float r = min(radius, min(half_sz.x, half_sz.y));
    float2 q = abs(p) - (half_sz - float2(r));
    return length(max(q, float2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

vertex UiOut ui_vert(uint vid [[vertex_id]], uint iid [[instance_id]],
                     constant float2 &viewport [[buffer(0)]],
                     device const UiInstanceIn *instances [[buffer(1)]]) {
    UiInstanceIn inst = instances[iid];
    float2 corner = float2(float(vid & 1u), float(vid >> 1u));
    float2 local = corner * inst.rect.zw;
    float2 pos = inst.rect.xy + local;
    float2 ndc = float2(pos.x / viewport.x * 2.0 - 1.0, 1.0 - pos.y / viewport.y * 2.0);
    UiOut out;
    out.position = float4(ndc, 0.0, 1.0);
    out.pos = pos;
    out.local = local;
    out.t = corner;
    out.rect = inst.rect;
    out.uv = inst.uv;
    out.color0 = inst.color0;
    out.color1 = inst.color1;
    out.params = inst.params;
    return out;
}

fragment float4 ui_frag(UiOut in [[stage_in]], texture2d<float> tex [[texture(0)]],
                        sampler smooth [[sampler(0)]]) {
    int kind = int(in.params.w + 0.5);
    if (kind == 0) {
        float2 half_sz = in.rect.zw * 0.5;
        float2 p = in.local - half_sz;
        float radius = in.params.x;
        float stroke = in.params.y;
        float chamfer = in.params.z;
        float d;
        if (chamfer > 0.5) {
            float c = min(chamfer, min(half_sz.x, half_sz.y) * 0.9);
            float d_box = max(abs(p.x) - half_sz.x, abs(p.y) - half_sz.y);
            float d_diag = (abs(p.x) + abs(p.y) - (half_sz.x + half_sz.y - c)) * 0.70710678;
            d = max(d_box, d_diag);
        } else if (radius > 0.5) {
            d = ui_rounded_sdf(p, half_sz, radius);
        } else {
            d = max(abs(p.x) - half_sz.x, abs(p.y) - half_sz.y);
        }
        float cov = clamp(0.5 - d, 0.0, 1.0);
        if (stroke > 0.0) {
            float inner = clamp(0.5 - (d + stroke), 0.0, 1.0);
            cov = max(cov - inner, 0.0);
        }
        if (cov <= 0.001) discard_fragment();
        int grad = int(in.uv.x + 0.5);
        float4 col = in.color0;
        if (grad == 1) {
            col = mix(in.color0, in.color1, clamp(in.t.y, 0.0, 1.0));
        } else if (grad == 2) {
            col = mix(in.color0, in.color1, clamp(in.t.x, 0.0, 1.0));
        } else if (grad == 3) {
            col = mix(in.color0, in.color1, smoothstep(0.0, 1.0, clamp(in.t.y, 0.0, 1.0)));
        } else if (grad == 4) {
            col = mix(in.color0, in.color1, smoothstep(0.0, 1.0, clamp(in.t.x, 0.0, 1.0)));
        }
        return float4(col.rgb, col.a * cov);
    } else if (kind == 1) {
        float2 n = in.t * 2.0 - 1.0;
        float d2 = dot(n, n);
        if (d2 >= 1.0) discard_fragment();
        float inv = 1.0 - d2;
        return float4(in.color0.rgb, in.color0.a * inv * inv);
    } else if (kind == 2) {
        float2 p = in.pos - in.uv.xy;
        float2 half_sz = in.uv.zw;
        float d = ui_rounded_sdf(p, half_sz, in.params.x);
        float spread = max(in.params.y, 1.0);
        float t = clamp(1.0 - max(d, 0.0) / spread, 0.0, 1.0);
        float a = in.color0.a * t * t * 0.68;
        if (a <= 0.002) discard_fragment();
        return float4(in.color0.rgb, a);
    } else if (kind == 3) {
        float sp = max(in.params.x, 4.0);
        float2 m = fmod(floor(in.pos), sp);
        if (m.x >= 1.0 || m.y >= 1.0) discard_fragment();
        return in.color0;
    } else if (kind == 4) {
        float2 uv = mix(in.uv.xy, in.uv.zw, in.t);
        float4 s = tex.sample(smooth, uv);
        float cov = 1.0;
        if (in.params.x > 0.5) {
            float2 half_sz = in.rect.zw * 0.5;
            float d = ui_rounded_sdf(in.local - half_sz, half_sz, in.params.x);
            cov = clamp(0.5 - d, 0.0, 1.0);
        }
        if (in.color1.x > 0.001) cov *= smoothstep(0.0, in.color1.x, in.t.x);
        if (in.color1.y > 0.001) cov *= smoothstep(0.0, in.color1.y, 1.0 - in.t.x);
        if (in.color1.z > 0.001) cov *= smoothstep(0.0, in.color1.z, in.t.y);
        if (in.color1.w > 0.001) cov *= smoothstep(0.0, in.color1.w, 1.0 - in.t.y);
        if (cov <= 0.001) discard_fragment();
        return float4(s.rgb * in.color0.rgb, s.a * in.color0.a * cov);
    } else {
        float2 uv = mix(in.uv.xy, in.uv.zw, in.t);
        float mask = tex.sample(smooth, uv).r;
        if (mask <= 0.002) discard_fragment();
        return float4(in.color0.rgb, in.color0.a * mask);
    }
}
";

/// The pipeline, the textures that views have given, and the instances of the last frames.
pub(crate) struct UiMetal {
    device: Retained<Device>,
    queue: Retained<Queue>,
    pipeline: Retained<Pipeline>,
    sampler: Retained<Sampler>,
    /// What shapes without a texture have bound.
    nothing: Retained<Texture>,
    textures: HashMap<u64, Retained<Texture>>,
    /// The frame that is drawn once, and the one that is kept ([`UiMetal::keep`]).
    once: List,
    kept: List,
}

/// A frame's draw calls, and its instances on the GPU.
struct List {
    batches: UiBatches,
    /// The instances of the frames on their way, and which of them the last frame taken has.
    instances: [Slot<Buffer>; FRAMES],
    at: usize,
}

impl UiMetal {
    /// Compiles the shaders.
    pub(crate) fn new(device: &Device, queue: &Queue) -> Result<Self, String> {
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), Some(&options()))
            .map_err(|e| format!("the interface's shaders do not compile: {e}"))?;
        let function = |name: &str| {
            library
                .newFunctionWithName(&NSString::from_str(name))
                .ok_or_else(|| format!("the interface's shaders have no {name}"))
        };
        let (vertex, fragment) = (function("ui_vert")?, function("ui_frag")?);
        Ok(Self {
            device: device.retain(),
            queue: queue.retain(),
            pipeline: pipeline(device, &vertex, &fragment, true)?,
            sampler: sampler(device, MTLSamplerMinMagFilter::Linear)?,
            nothing: texture_with_copies(
                device,
                (1, 1),
                MTLPixelFormat::RGBA8Unorm,
                MTLTextureUsage::ShaderRead,
                false,
            )
            .ok_or("Metal gave no texture")?,
            textures: HashMap::new(),
            once: List::new(),
            kept: List::new(),
        })
    }

    /// Takes a frame, which [`UiMetal::encode`] draws.
    pub(crate) fn take(&mut self, frame: &UiFrame) {
        self.take_textures(frame);
        self.once.fill(&self.device, frame);
    }

    /// Takes a frame that [`UiMetal::encode_kept`] draws from now on, as often as it is wanted.
    pub(crate) fn keep(&mut self, frame: &UiFrame) {
        self.take_textures(frame);
        self.kept.fill(&self.device, frame);
    }

    /// Lets go of the textures that a frame no longer needs, and makes those that it brings. One
    /// that the GPU still draws an older frame with stays until it is done.
    pub(crate) fn take_textures(&mut self, frame: &UiFrame) {
        for id in &frame.releases {
            self.textures.remove(id);
        }
        // The smaller copies, which keep a picture calm that is drawn smaller than it is.
        let mut copies = None;
        for upload in &frame.uploads {
            let Some(whole) = self.upload(upload) else { continue };
            if whole.mipmapLevelCount() > 1 {
                if copies.is_none() {
                    copies = self.queue.commandBuffer().and_then(|commands| {
                        let blit = commands.blitCommandEncoder()?;
                        Some((commands, blit))
                    });
                }
                if let Some((_, blit)) = &copies {
                    blit.generateMipmapsForTexture(&whole);
                }
            }
        }
        if let Some((commands, blit)) = copies {
            blit.endEncoding();
            commands.commit();
        }
    }

    /// Makes or changes a texture, and gives a whole new one.
    fn upload(&mut self, upload: &UiTextureUpload) -> Option<Retained<Texture>> {
        let (id, at, size, format, pixels) = match upload {
            UiTextureUpload::Full { id, width, height, format, pixels } => {
                (id, None, (*width, *height), format, pixels)
            }
            UiTextureUpload::SubRect { id, x, y, width, height, format, pixels } => {
                (id, Some((*x, *y)), (*width, *height), format, pixels)
            }
        };
        let (format, each) = match format {
            UiTextureFormat::Rgba8 => (MTLPixelFormat::RGBA8Unorm, 4),
            UiTextureFormat::Alpha8 => (MTLPixelFormat::R8Unorm, 1),
        };
        let row = (size.0 as usize).checked_mul(each)?;
        let length = row.checked_mul(size.1 as usize)?;
        if length == 0 || pixels.len() < length {
            return None;
        }
        let texture = match at {
            Some((x, y)) => {
                let texture = self.textures.get(id)?;
                let fits = (x as usize + size.0 as usize) <= texture.width()
                    && (y as usize + size.1 as usize) <= texture.height()
                    && texture.pixelFormat() == format;
                if !fits {
                    return None;
                }
                texture.clone()
            }
            None => {
                let copies = each == 4 && size.0 >= 4 && size.1 >= 4;
                let usage = MTLTextureUsage::ShaderRead;
                texture_with_copies(&self.device, size, format, usage, copies)?
            }
        };
        // SAFETY: the place is inside the texture, and `pixels` has all of its rows.
        unsafe {
            texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region(at.unwrap_or((0, 0)), size),
                0,
                NonNull::from(pixels.as_slice()).cast::<c_void>(),
                row,
            );
        }
        if at.is_some() {
            return None;
        }
        self.textures.insert(*id, texture.clone());
        Some(texture)
    }

    /// Draws the frame that was taken last over all of a target of this size.
    pub(crate) fn encode(&self, commands: &Commands, encoder: &RenderEncoder, size: (u32, u32)) {
        let place = [0, 0, size.0 as i32, size.1 as i32];
        self.run(&self.once, commands, encoder, place, size);
    }

    /// Draws the frame of [`UiMetal::keep`] into a part of a target of this size: `x`, `y` from the
    /// top left, width and height.
    pub(crate) fn encode_kept(
        &self,
        commands: &Commands,
        encoder: &RenderEncoder,
        place: [i32; 4],
        size: (u32, u32),
    ) {
        self.run(&self.kept, commands, encoder, place, size);
    }

    fn run(
        &self,
        list: &List,
        commands: &Commands,
        encoder: &RenderEncoder,
        place: [i32; 4],
        size: (u32, u32),
    ) {
        let slot = &list.instances[list.at];
        let Some(instances) = &slot.item else { return };
        let [from_left, from_top, w, h] = place;
        if list.batches.batches.is_empty() || w <= 0 || h <= 0 {
            return;
        }
        let (width, height) = (size.0 as i32, size.1 as i32);
        encoder.setViewport(viewport(place));
        encoder.setRenderPipelineState(&self.pipeline);
        let whole = [w as f32, h as f32];
        // SAFETY: Metal copies the two numbers now, and they are the shader's `viewport`.
        unsafe {
            encoder.setVertexBytes_length_atIndex(
                NonNull::from(&whole).cast(),
                size_of_val(&whole),
                0,
            );
            encoder.setVertexBuffer_offset_atIndex(Some(instances), 0, 1);
            encoder.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
            encoder.setFragmentTexture_atIndex(Some(&self.nothing), 0);
        }
        for &DrawBatch { start, count, tex_id, clip } in &list.batches.batches {
            let [x, y, w, h] = clip.unwrap_or([0, 0, w, h]);
            let (x, y) = (from_left.saturating_add(x), from_top.saturating_add(y));
            // Metal takes no clip that leaves the target.
            let (left, upper) = (x.clamp(0, width), y.clamp(0, height));
            let (right, lower) = (x.saturating_add(w).min(width), y.saturating_add(h).min(height));
            if right <= left || lower <= upper {
                continue;
            }
            let texture = match tex_id {
                Some(id) => match self.textures.get(&id) {
                    Some(texture) => Some(texture),
                    None => continue,
                },
                None => None,
            };
            encoder.setScissorRect(MTLScissorRect {
                x: left as usize,
                y: upper as usize,
                width: (right - left) as usize,
                height: (lower - upper) as usize,
            });
            // SAFETY: the batch's instances are in the buffer, at a multiple of their size, and
            // the shader reads no more than those. It is not written until these commands are done
            // (`read_by`).
            unsafe {
                if let Some(texture) = texture {
                    encoder.setFragmentTexture_atIndex(Some(texture), 0);
                }
                encoder.setVertexBufferOffset_atIndex(start as usize * size_of::<GpuInstance>(), 1);
                encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                    count as usize,
                );
            }
        }
        slot.read_by.replace(Some(commands.retain()));
    }
}

impl List {
    fn new() -> Self {
        Self {
            batches: UiBatches::default(),
            instances: std::array::from_fn(|_| Slot::empty()),
            at: 0,
        }
    }

    /// Batches a frame's commands, and gives the GPU their instances.
    fn fill(&mut self, device: &Device, frame: &UiFrame) {
        self.batches.fill(frame);
        self.at = (self.at + 1) % FRAMES;
        let slot = &mut self.instances[self.at];
        slot.wait();
        let instances = self.batches.instances.as_slice();
        let length = size_of_val(instances);
        if length == 0 {
            return;
        }
        if slot.item.as_ref().is_none_or(|buffer| buffer.length() < length) {
            let room = length.next_power_of_two().max(16 * 1024);
            slot.item =
                device.newBufferWithLength_options(room, MTLResourceOptions::StorageModeShared);
        }
        let Some(buffer) = &slot.item else {
            log::warn!(target: "video", "Metal gave no memory for the interface");
            self.batches.batches.clear();
            return;
        };
        // SAFETY: the buffer has at least `length` bytes in memory that the CPU shares, and no
        // commands read it now.
        unsafe {
            std::ptr::copy_nonoverlapping(
                instances.as_ptr().cast::<u8>(),
                buffer.contents().as_ptr().cast::<u8>(),
                length,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2_metal::{MTLCreateSystemDefaultDevice, MTLOrigin, MTLSize};

    use super::*;
    use crate::ui_gpu::{UiCmd, UiGrad};
    use crate::video::{pass, texture_with_copies};

    const SIDE: u32 = 64;
    /// Where the kept frame is drawn, if there is one.
    const KEPT: [i32; 4] = [32, 16, 32, 32];

    fn rect(rect: [f32; 4], color: [u8; 4]) -> UiCmd {
        UiCmd::Rect {
            rect,
            radius: 0.0,
            chamfer: 0.0,
            stroke: 0.0,
            color0: color,
            color1: color,
            grad: UiGrad::Solid,
        }
    }

    fn image(rect: [f32; 4], tex_id: u64, mask: bool) -> UiCmd {
        UiCmd::Image {
            rect,
            uv: [0.0, 0.0, 1.0, 1.0],
            radius: 0.0,
            tint: [255; 4],
            tex_id,
            mask,
            fade: [0.0; 4],
        }
    }

    /// Draws a frame, and gives a dot of the picture (red, green, blue).
    fn drawn(ui: &mut UiMetal, frame: &UiFrame) -> impl Fn(u32, u32) -> [u8; 3] + use<> {
        let usage = MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead;
        let format = MTLPixelFormat::BGRA8Unorm;
        let size = (SIDE, SIDE);
        let target = texture_with_copies(&ui.device, size, format, usage, false).expect("target");
        ui.take(frame);
        let commands = ui.queue.commandBuffer().expect("commands");
        let encoder = pass(&commands, &target, frame.clear).expect("pass");
        ui.encode(&commands, &encoder, size);
        ui.encode_kept(&commands, &encoder, KEPT, size);
        encoder.endEncoding();
        let (side, row) = (SIDE as usize, SIDE as usize * 4);
        let buffer = ui
            .device
            .newBufferWithLength_options(row * side, MTLResourceOptions::StorageModeShared)
            .expect("buffer");
        let blit = commands.blitCommandEncoder().expect("blit");
        // SAFETY: the buffer has room for all of the texture, and both are kept until the commands
        // are done, which is waited for.
        let dots = unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                &target,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize { width: side, height: side, depth: 1 },
                &buffer,
                0,
                row,
                row * side,
            );
            blit.endEncoding();
            commands.commit();
            commands.waitUntilCompleted();
            std::slice::from_raw_parts(buffer.contents().as_ptr().cast::<u8>(), row * side).to_vec()
        };
        move |x, y| {
            let at = (y * SIDE + x) as usize * 4;
            [dots[at + 2], dots[at + 1], dots[at]]
        }
    }

    fn ui() -> Option<UiMetal> {
        let Some(device) = MTLCreateSystemDefaultDevice() else {
            eprintln!("note: no GPU for Metal, so nothing was drawn");
            return None;
        };
        let queue = device.newCommandQueue().expect("queue");
        Some(UiMetal::new(&device, &queue).expect("the interface's shaders compile"))
    }

    #[test]
    fn shapes_blend_over_the_clear_colour_inside_their_clip() {
        let Some(mut ui) = ui() else { return };
        let mut frame = UiFrame::default();
        frame.begin((SIDE, SIDE), 1);
        frame.clear = [10, 20, 30, 255];
        frame.commands.extend([
            rect([0.0, 0.0, 16.0, 16.0], [200, 100, 0, 255]),
            rect([32.0, 0.0, 16.0, 16.0], [210, 220, 230, 128]),
            // A clip that leaves the window on two sides, and one with nothing in it.
            UiCmd::Clip([48, 48, 1000, 1000]),
            rect([0.0, 0.0, 64.0, 64.0], [0, 0, 255, 255]),
            UiCmd::Clip([-40, 0, 20, 64]),
            rect([0.0, 0.0, 64.0, 64.0], [255, 0, 0, 255]),
            UiCmd::Unclip,
            rect([0.0, 60.0, 4.0, 4.0], [0, 255, 0, 255]),
        ]);
        let dot = drawn(&mut ui, &frame);
        assert_eq!(dot(20, 20), [10, 20, 30]);
        assert_eq!(dot(8, 8), [200, 100, 0], "a colour comes out as it went in");
        let half = dot(40, 8);
        assert!(half.iter().zip([110, 120, 130]).all(|(&a, b)| a.abs_diff(b) <= 1), "{half:?}");
        assert_eq!(dot(63, 63), [0, 0, 255]);
        assert_eq!(dot(47, 47), [10, 20, 30]);
        assert_eq!(dot(2, 62), [0, 255, 0]);
    }

    #[test]
    fn a_picture_that_is_drawn_small_is_the_average_of_its_dots() {
        let Some(mut ui) = ui() else { return };
        let mut frame = UiFrame::default();
        frame.begin((SIDE, SIDE), 1);
        // Lines of one dot, black and white: without the smaller copies, a small one is stripes.
        let pixels = (0..256 * 256)
            .flat_map(|i| if (i / 256) % 2 == 0 { [255; 4] } else { [0, 0, 0, 255] })
            .collect();
        let format = UiTextureFormat::Rgba8;
        frame.uploads.push(UiTextureUpload::Full {
            id: 5,
            width: 256,
            height: 256,
            format,
            pixels,
        });
        frame.commands.push(image([0.0, 0.0, 30.0, 30.0], 5, false));
        let dot = drawn(&mut ui, &frame);
        for y in 2..28 {
            assert!(dot(15, y)[0].abs_diff(128) <= 2, "line {y}: {:?}", dot(15, y));
        }
    }

    #[test]
    fn a_kept_frame_is_drawn_in_its_place_and_its_pictures_change_alone() {
        let Some(mut ui) = ui() else { return };
        let camera = |shade| UiTextureUpload::Full {
            id: 9,
            width: 8,
            height: 8,
            format: UiTextureFormat::Rgba8,
            pixels: [shade, shade, shade, 255].repeat(64),
        };
        let mut bar = UiFrame::default();
        bar.begin((32, 32), 1);
        bar.uploads.push(camera(50));
        bar.commands.extend([
            image([0.0, 0.0, 8.0, 8.0], 9, false),
            UiCmd::Clip([16, 16, 8, 8]),
            rect([0.0, 0.0, 32.0, 32.0], [255, 0, 0, 255]),
        ]);
        ui.keep(&bar);
        let mut frame = UiFrame::default();
        frame.begin((SIDE, SIDE), 1);
        frame.commands.push(rect([0.0, 0.0, 64.0, 64.0], [0, 0, 200, 255]));
        // Other frames come and go under it, more often than there are buffers.
        for _ in 0..FRAMES * 2 {
            let dot = drawn(&mut ui, &frame);
            assert_eq!((dot(36, 20), dot(41, 20)), ([50; 3], [0, 0, 200]));
            assert_eq!(
                (dot(47, 40), dot(52, 36), dot(56, 36)),
                ([0, 0, 200], [255, 0, 0], [0, 0, 200])
            );
        }
        for shade in [90, 130] {
            bar.begin((32, 32), 1);
            bar.uploads.push(camera(shade));
            ui.take_textures(&bar);
            let dot = drawn(&mut ui, &frame);
            assert_eq!((dot(36, 20), dot(52, 36)), ([shade; 3], [255, 0, 0]));
        }
        assert_eq!(ui.textures.len(), 1);
    }

    #[test]
    fn a_texture_stays_until_it_is_released_and_takes_changes_in_a_part() {
        let Some(mut ui) = ui() else { return };
        let mut frame = UiFrame::default();
        let whole = |id| UiTextureUpload::Full {
            id,
            width: 8,
            height: 8,
            format: UiTextureFormat::Alpha8,
            pixels: vec![0; 64],
        };
        let part = |x| UiTextureUpload::SubRect {
            id: 7,
            x,
            y: 0,
            width: 4,
            height: 8,
            format: UiTextureFormat::Alpha8,
            pixels: vec![255; 32],
        };
        frame.begin((SIDE, SIDE), 1);
        // The second part leaves the texture, and is not taken.
        frame.uploads.extend([whole(7), part(4), part(6)]);
        frame.commands.push(image([0.0, 0.0, 64.0, 64.0], 7, true));
        let dot = drawn(&mut ui, &frame);
        assert_eq!((dot(4, 32), dot(60, 32)), ([0; 3], [255; 3]));
        // The next frames bring nothing, and draw it again, more often than there are buffers.
        for _ in 0..FRAMES * 2 {
            frame.begin((SIDE, SIDE), 1);
            frame.commands.push(image([0.0, 0.0, 64.0, 64.0], 7, true));
            assert_eq!(drawn(&mut ui, &frame)(60, 32), [255; 3]);
        }
        frame.begin((SIDE, SIDE), 1);
        frame.releases.push(7);
        frame.commands.push(image([0.0, 0.0, 64.0, 64.0], 7, true));
        assert_eq!(drawn(&mut ui, &frame)(60, 32), [0; 3]);
        assert!(ui.textures.is_empty());
    }
}
