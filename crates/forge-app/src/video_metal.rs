//! The window, its picture and what is over it, with Metal: macOS's own way to draw, which every
//! Mac that runs macOS 12 has. Whoever uses it sees what OpenGL's (`video.rs`) gives: the same
//! functions, the same places ([`crate::place`]) and the same picture.
//!
//! **The console writes its pixels once,** into a buffer that the GPU reads them from
//! ([`Video::map_pixels`]). There are [`FRAMES`] of them, so that the console writes one while
//! the GPU still reads another. Each pixel of the window is the average of the dots under it,
//! weighed by how much of it each covers, as with OpenGL, so dots stay sharp and even at any
//! size. The menu and messages are one image with straight alpha that is blended over the
//! picture, from a texture that is uploaded only when it changes. Colours are sRGB, which macOS
//! turns into the screen's own.
//!
//! **Buffers that a core on the GPU shares are not taken yet:** [`Video::sharing`] is `None`, so
//! such a core gives pixels. Every call to Metal goes through Objective-C, so this module allows
//! `unsafe`; most calls are safe in `objc2-metal`, and each one that is not says why it is sound.
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::error::Error;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

use forge_menu::canvas_size;
use objc2::Message;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
#[cfg(target_os = "macos")]
use objc2_app_kit::NSView;
use objc2_core_foundation::CGSize;
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBlitCommandEncoder, MTLBuffer, MTLClearColor, MTLCommandBuffer,
    MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue, MTLCompileOptions,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLFunction, MTLLanguageVersion, MTLLibrary,
    MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
    MTLSamplerState, MTLScissorRect, MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
#[cfg(target_os = "ios")]
use objc2_ui_kit::UIView;
#[cfg(target_os = "macos")]
use winit::dpi::LogicalSize;
use winit::dpi::PhysicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Fullscreen, Window};

use crate::place::{
    Place, bytes, dot_at, place, place_in_bounds, place_integer, place_overlay, top,
};
use crate::screen::{SharedBuffer, SharedPicture, Sharing};
use crate::ui_gpu::{
    GpuInstance, UiCmd, UiFrame, UiTextureFormat, UiTextureUpload, env_forces_software_ui, pack_cmd,
};

static NEXT_GPU_EPOCH: AtomicU64 = AtomicU64::new(1);

/// How many pictures can be on their way at once: one that the console writes, one that the GPU
/// draws, and one that waits to be shown.
const FRAMES: usize = 3;

/// What the window has: four bytes for each pixel, blue first.
const FORMAT: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm;

/// The shaders, in the Metal Shading Language, compiled when the window opens, so that building
/// needs no more than Apple's command line tools. What they do is OpenGL's (`video.rs`).
const SHADERS: &str = "
#include <metal_stdlib>
using namespace metal;

struct Covered {
    float4 position [[position]];
    float2 at;
};

// Covers the whole viewport, as a strip of four corners. It needs no vertices.
vertex Covered cover(uint id [[vertex_id]]) {
    float2 corner = float2(id & 1, id >> 1);
    Covered out;
    out.at = float2(corner.x, 1.0 - corner.y);
    out.position = float4(corner * 2.0 - 1.0, 0.0, 1.0);
    return out;
}

// Draws a texture over the whole viewport.
fragment float4 overlay(Covered in [[stage_in]], texture2d<float> image [[texture(0)]],
                        sampler smooth [[sampler(0)]]) {
    return image.sample(smooth, in.at);
}

// The picture's size in dots, the dots from one row to the next, and its place in the window:
// its left and top edges, and its size.
struct Picture {
    int2 size;
    int stride;
    float4 place;
};

// At most this many dots across a pixel, in each direction: a picture up to five times as large
// as its place.
constant int MOST = 6;

// Each pixel is the average of the dots under it, weighed by how much of the pixel each covers.
fragment float4 picture(Covered in [[stage_in]], constant Picture &picture [[buffer(0)]],
                        device const uchar4 *dots [[buffer(1)]]) {
    float2 per_pixel = float2(picture.size) / picture.place.zw;
    float2 centre = (in.position.xy - picture.place.xy) * per_pixel;
    float2 low = centre - 0.5 * per_pixel;
    float2 high = centre + 0.5 * per_pixel;
    int2 first = int2(floor(low));
    int2 last = min(int2(floor(high)), first + (MOST - 1));
    float3 sum = float3(0.0);
    float total = 0.0;
    for (int y = first.y; y <= last.y; y++) {
        float cover_y = min(high.y, float(y + 1)) - max(low.y, float(y));
        if (cover_y <= 0.0) continue;
        for (int x = first.x; x <= last.x; x++) {
            float weight = (min(high.x, float(x + 1)) - max(low.x, float(x))) * cover_y;
            if (weight <= 0.0) continue;
            int2 at = clamp(int2(x, y), int2(0), picture.size - 1);
            sum += weight * float3(dots[at.y * picture.stride + at.x].rgb) / 255.0;
            total += weight;
        }
    }
    return float4(sum / max(total, 1e-6), 1.0);
}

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

/// [`SHADERS`]' `Picture`.
#[repr(C)]
#[derive(Clone, Copy)]
struct PictureUniforms {
    size: [i32; 2],
    stride: i32,
    /// `float4` starts at a multiple of 16 bytes.
    _pad: i32,
    place: [f32; 4],
}

type Device = ProtocolObject<dyn MTLDevice>;
type Queue = ProtocolObject<dyn MTLCommandQueue>;
type Commands = ProtocolObject<dyn MTLCommandBuffer>;
type Buffer = ProtocolObject<dyn MTLBuffer>;
type Texture = ProtocolObject<dyn MTLTexture>;
type Pipeline = ProtocolObject<dyn MTLRenderPipelineState>;
type Sampler = ProtocolObject<dyn MTLSamplerState>;

/// Something that the GPU reads, with the last commands that read it: it is written again only
/// when they are done.
struct Slot<T: ?Sized> {
    item: Option<Retained<T>>,
    read_by: RefCell<Option<Retained<Commands>>>,
}

impl<T: ?Sized> Slot<T> {
    fn empty() -> Self {
        Self { item: None, read_by: RefCell::new(None) }
    }

    /// Waits until the GPU is done with it.
    fn wait(&mut self) {
        if let Some(commands) = self.read_by.get_mut().take() {
            commands.waitUntilCompleted();
        }
    }
}

#[derive(Clone, Copy)]
struct UiDrawBatch {
    start: usize,
    count: usize,
    tex_id: Option<u64>,
    clip: Option<[i32; 4]>,
}

/// A window with a picture, and perhaps something over it.
pub struct Video {
    device: Retained<Device>,
    queue: Retained<Queue>,
    layer: Retained<CAMetalLayer>,
    picture_pipeline: Retained<Pipeline>,
    overlay_pipeline: Retained<Pipeline>,
    ui_pipeline: Retained<Pipeline>,
    ui_textures: HashMap<u64, Retained<Texture>>,
    ui_dummy_tex: Retained<Texture>,
    ui_instances: Vec<GpuInstance>,
    ui_batches: Vec<UiDrawBatch>,
    ui_vbo: [Slot<Buffer>; FRAMES],
    ui_vbo_cap: [usize; FRAMES],
    ui_vbo_at: usize,
    last_scale: Cell<f64>,
    gpu_accelerated: bool,
    gpu_epoch: u64,
    sampler: Retained<Sampler>,
    /// The buffers of pixels, and the size of the picture in each.
    pixels: [(Slot<Buffer>, (u32, u32)); FRAMES],
    /// The buffer that is shown.
    shown: usize,
    /// The buffer that the console writes into now, and the size of its picture.
    writing: Option<(usize, (u32, u32))>,
    /// Where a picture without dots, or one that the GPU had no memory for, is written.
    spare: Vec<u8>,
    /// The textures of the image over the picture, and the one that is shown.
    overlays: [Slot<Texture>; FRAMES],
    overlay_at: usize,
    /// The picture's size.
    size: (u32, u32),
    overlay_is_on: bool,
    /// Whether the image over the picture covers the whole window, at its pixels: a front end's
    /// own menu.
    overlay_whole: bool,
    /// The picture's width for its height, or the window's shape.
    shape: Option<f64>,
    /// Integer scaling ([`place_integer`]).
    integer: bool,
    /// Optional top-left pixel bounds for the game picture (used by mobile Bezel touch mode).
    picture_bounds: Option<[i32; 4]>,
    /// The size that the layer's drawables have.
    drawable: Cell<(u32, u32)>,
    /// The last commands that were sent, for [`Video::error`].
    last: RefCell<Option<Retained<Commands>>>,
    /// The window. It is dropped last, as the layer is in its view.
    window: Window,
}

impl Video {
    /// Opens a window for pictures of this size, with standard system decorations.
    pub fn new(
        events: &ActiveEventLoop,
        title: &str,
        size: (u32, u32),
        fullscreen: bool,
    ) -> Result<Self, Box<dyn Error>> {
        Self::new_decorated(events, title, size, fullscreen, true)
    }

    /// Opens a window for pictures of this size, choosing whether the system draws window borders
    /// (`decorated = true`) or the application draws its own client-side decorations (`false`).
    pub fn new_decorated(
        events: &ActiveEventLoop,
        title: &str,
        size: (u32, u32),
        fullscreen: bool,
        decorated: bool,
    ) -> Result<Self, Box<dyn Error>> {
        #[cfg_attr(target_os = "ios", allow(unused_mut))]
        let mut attributes = Window::default_attributes().with_title(title);
        #[cfg(target_os = "macos")]
        {
            let (init_w, init_h) = crate::shell::initial_window_size().unwrap_or((960, 720));
            attributes = attributes
                .with_inner_size(LogicalSize::new(init_w, init_h))
                .with_decorations(decorated)
                .with_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
            // macOS shows the icon of the app's bundle, and winit's own does nothing here; it is
            // given as everywhere else.
            if crate::desktop::app().is_some() {
                let icon = crate::desktop::icon_rgba()
                    .and_then(|(rgba, (w, h))| winit::window::Icon::from_rgba(rgba, w, h).ok());
                attributes = attributes.with_window_icon(icon);
            }
        }
        #[cfg(target_os = "ios")]
        {
            let _ = (fullscreen, decorated);
        }
        let window = events.create_window(attributes)?;
        let device = MTLCreateSystemDefaultDevice().ok_or("there is no GPU for Metal")?;
        let queue = device.newCommandQueue().ok_or("Metal gave no command queue")?;
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), Some(&options()))
            .map_err(|e| format!("the shaders do not compile: {e}"))?;
        let function = |name: &str| {
            library
                .newFunctionWithName(&NSString::from_str(name))
                .ok_or_else(|| format!("the shaders have no {name}"))
        };
        let (cover, picture, overlay, ui_vert, ui_frag) = (
            function("cover")?,
            function("picture")?,
            function("overlay")?,
            function("ui_vert")?,
            function("ui_frag")?,
        );
        let picture_pipeline = pipeline(&device, &cover, &picture, false)?;
        let overlay_pipeline = pipeline(&device, &cover, &overlay, true)?;
        let ui_pipeline = pipeline(&device, &ui_vert, &ui_frag, true)?;
        let ui_dummy_tex =
            texture(&device, (1, 1), MTLPixelFormat::RGBA8Unorm, MTLTextureUsage::ShaderRead)
                .ok_or("Metal gave no dummy UI texture")?;
        let gpu_accelerated = !env_forces_software_ui();
        let gpu_epoch = NEXT_GPU_EPOCH.fetch_add(1, Ordering::Relaxed);
        let sampler = {
            let descriptor = MTLSamplerDescriptor::new();
            descriptor.setMinFilter(MTLSamplerMinMagFilter::Linear);
            descriptor.setMagFilter(MTLSamplerMinMagFilter::Linear);
            descriptor.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
            descriptor.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
            device.newSamplerStateWithDescriptor(&descriptor).ok_or("Metal gave no sampler")?
        };

        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(FORMAT);
        layer.setOpaque(true);
        let srgb = CGColorSpace::with_name(Some(
            // SAFETY: a constant of CoreGraphics, which is linked.
            unsafe { kCGColorSpaceSRGB },
        ));
        layer.setColorspace(srgb.as_deref());
        #[cfg(target_os = "macos")]
        {
            let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
                return Err("the window is not an AppKit window".into());
            };
            // SAFETY: it is the view of `window`, which outlives this call, and this runs on the
            // main thread, as winit's event loop does.
            let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
            // The layer is given before the view wants one, so that it hosts it as it is.
            view.setLayer(Some(&layer));
            view.setWantsLayer(true);
        }
        #[cfg(target_os = "ios")]
        {
            let RawWindowHandle::UiKit(handle) = window.window_handle()?.as_raw() else {
                return Err("the window is not a UIKit window".into());
            };
            // SAFETY: `ui_view` is the view of `window`, which outlives this call, and this runs
            // on the main thread as winit's event loop does.
            let view: &UIView = unsafe { handle.ui_view.cast().as_ref() };
            crate::ios_scene::attach_window(view);
            layer.setFrame(view.bounds());
            view.layer().addSublayer(&layer);
        }

        let video = Self {
            device,
            queue,
            layer,
            picture_pipeline,
            overlay_pipeline,
            ui_pipeline,
            ui_textures: HashMap::new(),
            ui_dummy_tex,
            ui_instances: Vec::with_capacity(512),
            ui_batches: Vec::with_capacity(64),
            ui_vbo: std::array::from_fn(|_| Slot::empty()),
            ui_vbo_cap: [0; FRAMES],
            ui_vbo_at: 0,
            last_scale: Cell::new(0.0),
            gpu_accelerated,
            gpu_epoch,
            sampler,
            pixels: std::array::from_fn(|_| (Slot::empty(), (0, 0))),
            shown: 0,
            writing: None,
            spare: Vec::new(),
            overlays: std::array::from_fn(|_| Slot::empty()),
            overlay_at: 0,
            size,
            overlay_is_on: false,
            overlay_whole: false,
            shape: None,
            integer: false,
            picture_bounds: None,
            drawable: Cell::new((0, 0)),
            last: RefCell::new(None),
            window,
        };
        let inner = video.window.inner_size();
        video.resize(inner.width, inner.height);
        log::info!(target: "video", "{}, Metal", video.device.name());
        Ok(video)
    }

    /// Follows the window's new size.
    pub fn resize(&self, width: u32, height: u32) {
        let size = (width.max(1), height.max(1));
        let scale = self.window.scale_factor();
        if self.drawable.get() == size && (self.last_scale.get() - scale).abs() < 1e-4 {
            return;
        }
        self.last_scale.set(scale);
        self.layer.setContentsScale(scale);
        #[cfg(target_os = "ios")]
        if let Ok(handle) = self.window.window_handle()
            && let RawWindowHandle::UiKit(uikit) = handle.as_raw()
        {
            // SAFETY: `ui_view` belongs to `self.window` and runs on the main thread.
            let view: &UIView = unsafe { uikit.ui_view.cast().as_ref() };
            self.layer.setFrame(view.bounds());
        }
        if self.drawable.get() != size {
            self.layer.setDrawableSize(CGSize::new(f64::from(size.0), f64::from(size.1)));
            self.drawable.set(size);
        }
    }

    /// Physical-pixel safe-area insets `[left, top, right, bottom]` (notch, Dynamic Island, home
    /// indicator on iOS; zeros on macOS).
    #[must_use]
    pub fn safe_area_insets(&self) -> [f32; 4] {
        #[cfg(target_os = "ios")]
        if let Ok(handle) = self.window.window_handle()
            && let RawWindowHandle::UiKit(uikit) = handle.as_raw()
        {
            // SAFETY: `ui_view` belongs to `self.window` and runs on the main thread.
            let view: &UIView = unsafe { uikit.ui_view.cast().as_ref() };
            let insets = view.safeAreaInsets();
            let scale = self.window.scale_factor() as f32;
            return [
                (insets.left as f32 * scale).max(0.0),
                (insets.top as f32 * scale).max(0.0),
                (insets.right as f32 * scale).max(0.0),
                (insets.bottom as f32 * scale).max(0.0),
            ];
        }
        [0.0; 4]
    }

    /// Host display metrics (DPI scale, touch availability, safe-area insets, and dark mode).
    #[must_use]
    pub fn display_metrics(&self) -> crate::shell::DisplayMetrics {
        crate::shell::DisplayMetrics {
            scale: self.window.scale_factor() as f32,
            touch: cfg!(target_os = "ios"),
            insets: self.safe_area_insets(),
            dark_mode: self.is_dark_mode(),
        }
    }

    /// Whether the window fills its screen.
    pub fn is_fullscreen(&self) -> bool {
        self.window.fullscreen().is_some()
    }

    /// Makes the window fill its screen, or not. The pointer stays, for a double click.
    pub fn set_fullscreen(&self, full: bool) {
        self.window.set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
    }

    /// Sets the window's title.
    pub fn set_title(&self, title: &str) {
        self.window.set_title(title);
    }

    /// Minimizes the desktop window.
    pub fn minimize(&self) {
        self.window.set_minimized(true);
    }

    /// Whether the desktop window is currently maximized.
    #[must_use]
    pub fn is_maximized(&self) -> bool {
        self.window.is_maximized()
    }

    /// Toggles maximized state on the desktop window and returns the new state.
    pub fn toggle_maximize(&self) -> bool {
        let next = !self.window.is_maximized();
        self.window.set_maximized(next);
        next
    }

    /// Begins an interactive window move drag (client-side decorations).
    pub fn drag_window(&self) {
        let _ = self.window.drag_window();
    }

    /// Begins an interactive edge resize drag (client-side decorations).
    pub fn drag_resize_window(&self, direction: winit::window::ResizeDirection) {
        let _ = self.window.drag_resize_window(direction);
    }

    /// Updates the desktop window cursor icon.
    pub fn set_cursor_icon(&self, icon: winit::window::CursorIcon) {
        self.window.set_cursor(icon);
    }

    /// OS dark/light theme preference reported by the windowing system, when available.
    #[must_use]
    pub fn is_dark_mode(&self) -> Option<bool> {
        self.window.theme().map(|t| t == winit::window::Theme::Dark)
    }

    /// The window's pixels for one of its points.
    #[must_use]
    pub fn scale_factor(&self) -> f64 {
        self.window.scale_factor()
    }

    /// The window's size in pixels, which a picture of its own size fills dot for dot.
    pub fn window_pixels(&self) -> (u32, u32) {
        let size = self.window_size();
        (size.width, size.height)
    }

    /// The window's size in pixels.
    fn window_size(&self) -> PhysicalSize<u32> {
        self.window.inner_size()
    }

    /// Sets whether showing a picture waits for the screen. Without it, the game alone keeps the
    /// time. On iOS, Core Animation always paces presentation.
    pub fn set_vsync(&self, on: bool) {
        #[cfg(target_os = "macos")]
        self.layer.setDisplaySyncEnabled(on);
        #[cfg(target_os = "ios")]
        let _ = on;
    }

    /// Sets the picture's width for its height. `None` is the window's shape.
    pub fn set_shape(&mut self, shape: Option<f64>) {
        self.shape = shape;
    }

    /// Sets whether the picture's height is a whole multiple of its lines ([`place_integer`]).
    pub fn set_integer(&mut self, on: bool) {
        self.integer = on;
    }

    /// Constrains where the game picture is fitted inside the window (top-left `[x, y, w, h]`),
    /// or `None` to fit the full window.
    pub fn set_picture_bounds(&mut self, bounds: Option<[i32; 4]>) {
        self.picture_bounds = bounds;
    }

    /// Where the picture is in a window of this size.
    fn picture_place(&self, width: u32, height: u32) -> Place {
        if let Some(bounds) = self.picture_bounds {
            return place_in_bounds(height, bounds, self.shape, self.integer, self.size);
        }
        if self.integer {
            place_integer(width, height, self.shape, self.size)
        } else {
            place(width, height, self.shape)
        }
    }

    /// The size of the picture that is shown.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The pixel size of the area where the console's picture is drawn in the current window
    /// (after applying the active aspect ratio), or `(0, 0)` when the window is minimized.
    pub(crate) fn picture_viewport(&self) -> (u32, u32) {
        let window = self.window_size();
        if window.width == 0 || window.height == 0 {
            return (0, 0);
        }
        let [_, _, w, h] = place(window.width, window.height, self.shape);
        (w.unsigned_abs(), h.unsigned_abs())
    }

    /// Which dot of the picture is at this point of the window, for light guns and others that
    /// point. It can be outside of the picture.
    pub fn dot_at(&self, point: (f64, f64)) -> (i32, i32) {
        let window = self.window_size();
        dot_at(self.picture_place(window.width, window.height), self.size, point)
    }

    /// How large the image over the picture has to be now.
    pub fn overlay_size(&self) -> (u32, u32) {
        let window = self.window_size();
        if window.width == 0 || window.height == 0 {
            return canvas_size(0, 0);
        }
        if self.overlay_whole {
            return (window.width, window.height);
        }
        let [_, _, w, h] = place_overlay(window.width, window.height, self.shape);
        canvas_size(w.unsigned_abs(), h.unsigned_abs())
    }

    /// Where the image over the picture is in the window.
    fn overlay_place(&self, width: u32, height: u32) -> Place {
        if self.overlay_whole {
            return [0, 0, width as i32, height as i32];
        }
        place_overlay(width, height, self.shape)
    }

    /// **Puts the image over the picture over the whole window,** at the window's own pixels
    /// ([`Video::window_pixels`]), for a front end's own menu, or back over the picture.
    pub fn set_overlay_whole(&mut self, whole: bool) {
        self.overlay_whole = whole;
    }

    /// Which dot of the image over the picture ([`Video::overlay_size`]) is at this point of
    /// the window, for a tap on a menu or a list. It can be outside of the image.
    pub fn overlay_dot_at(&self, point: (f64, f64)) -> (i32, i32) {
        let window = self.window_size();
        let place = self.overlay_place(window.width, window.height);
        dot_at(place, self.overlay_size(), point)
    }

    /// Shows this image over the picture from now on, or none. It has four bytes for each dot.
    pub fn set_overlay(&mut self, image: Option<(&[u8], (u32, u32))>) {
        self.overlay_is_on = image.is_some();
        let Some((rgba, (width, height))) = image else { return };
        assert_eq!(rgba.len(), bytes((width, height)));
        if width == 0 || height == 0 {
            self.overlay_is_on = false;
            return;
        }
        let at = (self.overlay_at + 1) % FRAMES;
        let slot = &mut self.overlays[at];
        slot.wait();
        let fits = slot
            .item
            .as_ref()
            .is_some_and(|t| (t.width(), t.height()) == (width as usize, height as usize));
        if !fits {
            slot.item = texture(&self.device, (width, height), RGBA, MTLTextureUsage::ShaderRead);
        }
        let Some(overlay) = &slot.item else {
            log::warn!(target: "video", "Metal gave no texture for the menu");
            self.overlay_is_on = false;
            return;
        };
        // SAFETY: the texture is `width` by `height`, with four bytes for each dot as `rgba`
        // has, and no commands read it now.
        unsafe {
            overlay.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region((0, 0), (width, height)),
                0,
                NonNull::from(rgba).cast(),
                bytes((width, 1)),
            );
        }
        self.overlay_at = at;
    }

    /// Updates a rectangular sub-region `(x, y, width, height)` of the active overlay texture.
    pub fn update_overlay_region(&mut self, x: i32, y: i32, width: u32, height: u32, rgba: &[u8]) {
        if !self.overlay_is_on || width == 0 || height == 0 || x < 0 || y < 0 {
            return;
        }
        assert_eq!(rgba.len(), bytes((width, height)));
        let slot = &mut self.overlays[self.overlay_at];
        slot.wait();
        let Some(overlay) = &slot.item else { return };
        if (x as usize).saturating_add(width as usize) > overlay.width()
            || (y as usize).saturating_add(height as usize) > overlay.height()
        {
            return;
        }
        // SAFETY: the sub-region fits within `overlay`, `rgba` is tightly packed RGBA8 of
        // `width * height * 4` bytes, and no GPU command is reading this slot after `slot.wait()`.
        unsafe {
            overlay.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region((x as u32, y as u32), (width, height)),
                0,
                NonNull::from(rgba).cast(),
                bytes((width, 1)),
            );
        }
    }

    /// Memory for the next picture's pixels, of this size: the buffer that the GPU reads them
    /// from, so nothing copies them. [`Video::upload_pixels`] shows them.
    pub(crate) fn map_pixels(&mut self, size: (u32, u32)) -> &mut [u8] {
        let length = bytes(size);
        let at = (self.shown + 1) % FRAMES;
        self.writing = Some((at, size));
        let (slot, _) = &mut self.pixels[at];
        slot.wait();
        if length > 0 && slot.item.as_ref().is_none_or(|b| b.length() < length) {
            slot.item = self.device.newBufferWithLength_options(
                length,
                MTLResourceOptions::CPUCacheModeDefaultCache
                    | MTLResourceOptions::StorageModeShared,
            );
        }
        match &slot.item {
            Some(buffer) if length > 0 => {
                // SAFETY: the buffer is in memory that the CPU shares, and has at least `length`
                // bytes. No commands read it now, and none will until `upload_pixels`, which
                // needs `&mut self`, as the next call does: the slice is gone by then.
                unsafe { std::slice::from_raw_parts_mut(buffer.contents().as_ptr().cast(), length) }
            }
            _ => {
                if length > 0 {
                    log::warn!(target: "video", "Metal gave no memory for the picture");
                }
                self.spare.resize(length, 0);
                &mut self.spare
            }
        }
    }

    /// Shows the pixels that were written since [`Video::map_pixels`], from the next drawing on.
    pub(crate) fn upload_pixels(&mut self) {
        let Some((at, size)) = self.writing.take() else { return };
        let written = bytes(size) == 0 || self.pixels[at].0.item.is_some();
        if !written {
            return;
        }
        self.pixels[at].1 = size;
        self.shown = at;
        self.size = size;
    }

    /// Shows these pixels, of this size, as [`Video::map_pixels`] and [`Video::upload_pixels`]
    /// do. For a picture that is not the console's, such as that of a saved state.
    pub fn set_pixels(&mut self, size: (u32, u32), rgba: &[u8]) {
        let into = self.map_pixels(size);
        if into.len() == rgba.len() {
            into.copy_from_slice(rgba);
        } else {
            into.fill(0);
        }
        self.upload_pixels();
    }

    /// Which GPU draws, if it can share buffers with a core: none yet with Metal.
    pub(crate) fn sharing(&self) -> Option<Sharing> {
        None
    }

    /// Takes buffers that a core shares: not with Metal yet, so the core gives pixels.
    pub(crate) fn import(&mut self, buffers: Vec<SharedBuffer>) -> Result<(), String> {
        drop(buffers);
        Err("Metal cannot share buffers here yet".into())
    }

    /// Shows a picture in a shared buffer: none can be shared with Metal yet.
    pub(crate) fn show_shared(&mut self, picture: SharedPicture) -> Result<(), String> {
        Err(format!("buffer {} was never shared", picture.id))
    }

    /// Returns `true` when Metal GPU acceleration is enabled for 2D UI rendering.
    #[must_use]
    pub fn is_gpu_accelerated(&self) -> bool {
        self.gpu_accelerated
    }

    /// Monotonic GPU context epoch for texture upload invalidation.
    #[must_use]
    pub fn gpu_epoch(&self) -> u64 {
        self.gpu_epoch
    }

    /// Renders and presents a GPU 2D UI display list directly on Metal.
    pub fn draw_ui(&mut self, frame: &UiFrame) -> bool {
        self.draw_ui_inner(frame, false)
    }

    /// Renders the paused game picture and composites a GPU 2D UI display list directly on top.
    /// A view's display list in a part of the window, on the GPU: not drawn here yet, so its
    /// view draws it on the CPU.
    pub fn set_ui_layer(&mut self, frame: Option<&UiFrame>, place: [i32; 4]) -> bool {
        let _ = (frame, place);
        false
    }

    /// See the OpenGL video's `draw_ui_over`.
    pub fn draw_ui_over(&mut self, frame: &UiFrame) -> bool {
        self.draw_ui_inner(frame, true)
    }

    fn draw_ui_inner(&mut self, frame: &UiFrame, over_picture: bool) -> bool {
        if !self.gpu_accelerated {
            return false;
        }
        for id in &frame.releases {
            self.ui_textures.remove(id);
        }
        for upload in &frame.uploads {
            match upload {
                UiTextureUpload::Full { id, width, height, format, pixels } => {
                    if *width == 0 || *height == 0 {
                        continue;
                    }
                    let (mtl_fmt, bpp) = match format {
                        UiTextureFormat::Rgba8 => (MTLPixelFormat::RGBA8Unorm, 4usize),
                        UiTextureFormat::Alpha8 => (MTLPixelFormat::R8Unorm, 1usize),
                    };
                    let Some(tex) = texture(
                        &self.device,
                        (*width, *height),
                        mtl_fmt,
                        MTLTextureUsage::ShaderRead,
                    ) else {
                        continue;
                    };
                    let region = MTLRegion {
                        origin: MTLOrigin { x: 0, y: 0, z: 0 },
                        size: MTLSize {
                            width: *width as usize,
                            height: *height as usize,
                            depth: 1,
                        },
                    };
                    let Some(expected) = (*width as usize)
                        .checked_mul(*height as usize)
                        .and_then(|n| n.checked_mul(bpp))
                    else {
                        continue;
                    };
                    if pixels.len() < expected {
                        continue;
                    }
                    if let Some(ptr) = NonNull::new(pixels.as_ptr().cast_mut().cast::<c_void>()) {
                        // SAFETY: `pixels` holds at least `width * height * bpp` bytes for `region`.
                        unsafe {
                            tex.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                                region,
                                0,
                                ptr,
                                *width as usize * bpp,
                            );
                        }
                    }
                    self.ui_textures.insert(*id, tex);
                }
                UiTextureUpload::SubRect { id, x, y, width, height, format, pixels } => {
                    if *width == 0 || *height == 0 {
                        continue;
                    }
                    let Some(tex) = self.ui_textures.get(id) else { continue };
                    let bpp = match format {
                        UiTextureFormat::Rgba8 => 4usize,
                        UiTextureFormat::Alpha8 => 1usize,
                    };
                    if (*x as usize).saturating_add(*width as usize) > tex.width()
                        || (*y as usize).saturating_add(*height as usize) > tex.height()
                    {
                        continue;
                    }
                    let Some(expected) = (*width as usize)
                        .checked_mul(*height as usize)
                        .and_then(|n| n.checked_mul(bpp))
                    else {
                        continue;
                    };
                    if pixels.len() < expected {
                        continue;
                    }
                    let region = MTLRegion {
                        origin: MTLOrigin { x: *x as usize, y: *y as usize, z: 0 },
                        size: MTLSize {
                            width: *width as usize,
                            height: *height as usize,
                            depth: 1,
                        },
                    };
                    if let Some(ptr) = NonNull::new(pixels.as_ptr().cast_mut().cast::<c_void>()) {
                        // SAFETY: `region` fits inside `tex` and `pixels` holds at least
                        // `width * height * bpp` bytes.
                        unsafe {
                            tex.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                                region,
                                0,
                                ptr,
                                *width as usize * bpp,
                            );
                        }
                    }
                }
            }
        }
        self.ui_instances.clear();
        self.ui_batches.clear();
        let mut cur_clip: Option<[i32; 4]> = None;
        for &cmd in &frame.commands {
            match cmd {
                UiCmd::Clip(c) => cur_clip = Some(c),
                UiCmd::Unclip => cur_clip = None,
                other => {
                    let Some((inst, tex_id)) = pack_cmd(other) else { continue };
                    let idx = self.ui_instances.len();
                    self.ui_instances.push(inst);
                    if let Some(last) = self.ui_batches.last_mut()
                        && last.clip == cur_clip
                        && (tex_id.is_none() || last.tex_id.is_none() || last.tex_id == tex_id)
                    {
                        if last.tex_id.is_none() {
                            last.tex_id = tex_id;
                        }
                        last.count += 1;
                    } else {
                        self.ui_batches.push(UiDrawBatch {
                            start: idx,
                            count: 1,
                            tex_id,
                            clip: cur_clip,
                        });
                    }
                }
            }
        }
        let window = self.window_size();
        if window.width == 0 || window.height == 0 {
            return true;
        }
        self.resize(window.width, window.height);
        let slot_idx = self.ui_vbo_at;
        self.ui_vbo_at = (self.ui_vbo_at + 1) % FRAMES;
        if !self.ui_instances.is_empty() {
            let byte_len = std::mem::size_of_val(self.ui_instances.as_slice());
            self.ui_vbo[slot_idx].wait();
            if self.ui_vbo_cap[slot_idx] < byte_len || self.ui_vbo[slot_idx].item.is_none() {
                let next_cap = byte_len.next_power_of_two().max(16 * 1024);
                self.ui_vbo[slot_idx].item = self
                    .device
                    .newBufferWithLength_options(next_cap, MTLResourceOptions::StorageModeShared);
                self.ui_vbo_cap[slot_idx] = next_cap;
            }
            if let Some(inst_buf) = &self.ui_vbo[slot_idx].item {
                // SAFETY: shared Metal buffer has at least `byte_len` bytes and is idle.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.ui_instances.as_ptr().cast::<u8>(),
                        inst_buf.contents().as_ptr().cast::<u8>(),
                        byte_len,
                    );
                }
            }
        }
        autoreleasepool(|_| {
            let Some(drawable) = self.layer.nextDrawable() else { return };
            let Some(commands) = self.queue.commandBuffer() else { return };
            let target = drawable.texture();
            let (tw, th) = (target.width(), target.height());
            if tw == 0 || th == 0 {
                return;
            }
            if over_picture {
                let size = (tw as u32, th as u32);
                self.encode(
                    &commands,
                    &target,
                    size,
                    Some(self.picture_place(size.0, size.1)),
                    false,
                );
            }
            let pass = MTLRenderPassDescriptor::renderPassDescriptor();
            // SAFETY: color attachment 0 always exists on a newly created descriptor.
            let color = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            color.setTexture(Some(&target));
            if over_picture {
                color.setLoadAction(MTLLoadAction::Load);
            } else {
                color.setLoadAction(MTLLoadAction::Clear);
                color.setClearColor(MTLClearColor {
                    red: f64::from(frame.clear[0]) / 255.0,
                    green: f64::from(frame.clear[1]) / 255.0,
                    blue: f64::from(frame.clear[2]) / 255.0,
                    alpha: 1.0,
                });
            }
            color.setStoreAction(MTLStoreAction::Store);
            let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&pass) else { return };
            encoder.setViewport(MTLViewport {
                originX: 0.0,
                originY: 0.0,
                width: tw as f64,
                height: th as f64,
                znear: 0.0,
                zfar: 1.0,
            });
            if !self.ui_instances.is_empty()
                && let Some(inst_buf) = &self.ui_vbo[slot_idx].item
            {
                let vp = [tw as f32, th as f32];
                encoder.setRenderPipelineState(&self.ui_pipeline);
                // SAFETY: `vp` is valid for the duration of `setVertexBytes`.
                unsafe {
                    encoder.setVertexBytes_length_atIndex(
                        NonNull::from(&vp).cast(),
                        std::mem::size_of_val(&vp),
                        0,
                    );
                    encoder.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
                    encoder.setFragmentTexture_atIndex(Some(&self.ui_dummy_tex), 0);
                }
                let full_scissor = MTLScissorRect { x: 0, y: 0, width: tw, height: th };
                for &UiDrawBatch { start, count, tex_id, clip } in &self.ui_batches {
                    let sc = if let Some([cx, cy, cw, ch]) = clip {
                        let x0 = cx.max(0);
                        let y0 = cy.max(0);
                        let x1 = cx.saturating_add(cw).min(tw.min(i32::MAX as usize) as i32);
                        let y1 = cy.saturating_add(ch).min(th.min(i32::MAX as usize) as i32);
                        if x1 <= x0 || y1 <= y0 {
                            continue;
                        }
                        MTLScissorRect {
                            x: x0 as usize,
                            y: y0 as usize,
                            width: (x1 - x0) as usize,
                            height: (y1 - y0) as usize,
                        }
                    } else {
                        full_scissor
                    };
                    encoder.setScissorRect(sc);
                    // SAFETY: offset is aligned and within `inst_buf`.
                    unsafe {
                        if let Some(tid) = tex_id {
                            let Some(tex) = self.ui_textures.get(&tid) else { continue };
                            encoder.setFragmentTexture_atIndex(Some(tex), 0);
                        }
                        encoder.setVertexBuffer_offset_atIndex(
                            Some(inst_buf),
                            start * std::mem::size_of::<GpuInstance>(),
                            1,
                        );
                        encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                            MTLPrimitiveType::TriangleStrip,
                            0,
                            4,
                            count,
                        );
                    }
                }
                self.ui_vbo[slot_idx].read_by.replace(Some(commands.retain()));
            }
            encoder.endEncoding();
            self.window.pre_present_notify();
            commands.presentDrawable(ProtocolObject::from_ref(&*drawable));
            commands.commit();
            self.last.replace(Some(commands));
        });
        true
    }

    /// Shows the picture again, with what is over it.
    pub fn show(&self) {
        let window = self.window_size();
        if window.width == 0 || window.height == 0 {
            return;
        }
        self.resize(window.width, window.height);
        autoreleasepool(|_| {
            let Some(drawable) = self.layer.nextDrawable() else { return };
            let Some(commands) = self.queue.commandBuffer() else { return };
            let target = drawable.texture();
            let size = (target.width() as u32, target.height() as u32);
            self.encode(&commands, &target, size, Some(self.picture_place(size.0, size.1)), true);
            self.window.pre_present_notify();
            commands.presentDrawable(ProtocolObject::from_ref(&*drawable));
            commands.commit();
            self.last.replace(Some(commands));
        });
    }

    /// The last picture as it is in the window, with what is over it: its size, and three bytes
    /// for each dot.
    pub fn capture(&self) -> Option<((u32, u32), Vec<u8>)> {
        let window = self.window_size();
        if window.width == 0 || window.height == 0 {
            return None;
        }
        let size = (window.width, window.height);
        let place = if self.overlay_is_on {
            self.overlay_place(size.0, size.1)
        } else {
            self.picture_place(size.0, size.1)
        };
        let picture = Some(self.picture_place(size.0, size.1));
        let bgra = self.read(size, picture, true, place)?;
        let (width, height) = (place[2].unsigned_abs(), place[3].unsigned_abs());
        let rgb = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
        Some(((width, height), rgb))
    }

    /// The picture that is shown, at its own size, with four bytes for each dot and the top row
    /// first: for the picture of a saved state. It is read from the GPU only now.
    pub fn picture(&self) -> Option<((u32, u32), Vec<u8>)> {
        let (width, height) = self.size;
        let (w, h) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
        if w == 0 || h == 0 {
            return None;
        }
        let whole = [0, 0, w, h];
        let bgra = self.read(self.size, Some(whole), false, whole)?;
        let rgba = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
        Some((self.size, rgba))
    }

    /// Draws a window of this size into a texture of its own, and reads `place` of it back:
    /// four bytes for each dot, blue first, and the top row first.
    fn read(
        &self,
        size: (u32, u32),
        picture: Option<Place>,
        overlay: bool,
        place: Place,
    ) -> Option<Vec<u8>> {
        let [x, _, w, h] = place;
        let (width, height) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
        let (x, y) = (u32::try_from(x).ok()?, u32::try_from(top(place, size.1)).ok()?);
        if width == 0 || height == 0 || x + width > size.0 || y + height > size.1 {
            return None;
        }
        autoreleasepool(|_| {
            let usage = MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead;
            let target = texture(&self.device, size, FORMAT, usage)?;
            let length = bytes((width, height));
            let buffer = self
                .device
                .newBufferWithLength_options(length, MTLResourceOptions::StorageModeShared)?;
            let commands = self.queue.commandBuffer()?;
            self.encode(&commands, &target, size, picture, overlay);
            let blit = commands.blitCommandEncoder()?;
            // SAFETY: the place is inside the texture, as was checked, and the buffer has four
            // bytes for each of its dots, without anything between the rows. Both are kept until
            // the commands are done.
            unsafe {
                blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                    &target,
                    0,
                    0,
                    MTLOrigin { x: x as usize, y: y as usize, z: 0 },
                    MTLSize { width: width as usize, height: height as usize, depth: 1 },
                    &buffer,
                    0,
                    bytes((width, 1)),
                    length,
                );
            }
            blit.endEncoding();
            commands.commit();
            commands.waitUntilCompleted();
            let failed = commands.status() == MTLCommandBufferStatus::Error;
            self.last.replace(Some(commands));
            if failed {
                return None;
            }
            // SAFETY: the commands are done, and the buffer is in memory that the CPU shares,
            // with `length` bytes.
            let read = unsafe {
                std::slice::from_raw_parts(buffer.contents().as_ptr().cast::<u8>(), length)
            };
            Some(read.to_vec())
        })
    }

    /// Draws into `target`, of this size: black, the picture in its place if there is one, and
    /// what is over it if `overlay` and there is something.
    fn encode(
        &self,
        commands: &Commands,
        target: &Texture,
        size: (u32, u32),
        picture: Option<Place>,
        overlay: bool,
    ) {
        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        // SAFETY: a render pass has colour attachment 0.
        let colour = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        colour.setTexture(Some(target));
        colour.setLoadAction(MTLLoadAction::Clear);
        colour.setStoreAction(MTLStoreAction::Store);
        colour.setClearColor(MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 });
        let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&pass) else { return };
        let (pixels, (width, height)) = &self.pixels[self.shown];
        if let (Some(place), Some(dots)) = (picture, &pixels.item)
            && *width > 0
            && *height > 0
            && place[2] > 0
            && place[3] > 0
        {
            let [x, _, w, h] = place;
            let y = top(place, size.1);
            let uniforms = PictureUniforms {
                size: [*width as i32, *height as i32],
                stride: *width as i32,
                _pad: 0,
                place: [x as f32, y as f32, w as f32, h as f32],
            };
            encoder.setRenderPipelineState(&self.picture_pipeline);
            encoder.setViewport(viewport([x, y, w, h]));
            // SAFETY: the uniforms are `Picture` of the shader, which Metal copies now. The
            // buffer has a picture of `width` by `height` dots, which is all that the shader
            // reads, and it is not written until these commands are done (`read_by`).
            unsafe {
                encoder.setFragmentBytes_length_atIndex(
                    NonNull::from(&uniforms).cast::<c_void>(),
                    size_of::<PictureUniforms>(),
                    0,
                );
                encoder.setFragmentBuffer_offset_atIndex(Some(dots), 0, 1);
                encoder.drawPrimitives_vertexStart_vertexCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                );
            }
            pixels.read_by.replace(Some(commands.retain()));
        }
        let slot = &self.overlays[self.overlay_at];
        if overlay
            && self.overlay_is_on
            && let Some(image) = &slot.item
        {
            let place = self.overlay_place(size.0, size.1);
            let [x, _, w, h] = place;
            encoder.setRenderPipelineState(&self.overlay_pipeline);
            encoder.setViewport(viewport([x, top(place, size.1), w, h]));
            // SAFETY: the texture and sampler are the shader's, and the texture is not written
            // until these commands are done (`read_by`).
            unsafe {
                encoder.setFragmentTexture_atIndex(Some(image), 0);
                encoder.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
                encoder.drawPrimitives_vertexStart_vertexCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                );
            }
            slot.read_by.replace(Some(commands.retain()));
        }
        encoder.endEncoding();
    }

    /// Whether Metal has had an error, for checks: the code of the last commands' error.
    pub fn error(&self) -> Option<u32> {
        let last = self.last.borrow();
        let commands = last.as_ref()?;
        if commands.status() != MTLCommandBufferStatus::Error {
            return None;
        }
        Some(commands.error().map_or(u32::MAX, |e| e.code() as u32))
    }
}

/// What the image over the picture has: four bytes for each dot, red first.
const RGBA: MTLPixelFormat = MTLPixelFormat::RGBA8Unorm;

/// The language of [`SHADERS`]: 2.3, which macOS 11 and later have.
fn options() -> Retained<MTLCompileOptions> {
    let options = MTLCompileOptions::new();
    options.setLanguageVersion(MTLLanguageVersion::Version2_3);
    options
}

/// A pipeline that draws into the window's format, blending with straight alpha if `blend`. The
/// window's own alpha stays as it is.
fn pipeline(
    device: &Device,
    vertex: &ProtocolObject<dyn MTLFunction>,
    fragment: &ProtocolObject<dyn MTLFunction>,
    blend: bool,
) -> Result<Retained<Pipeline>, String> {
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setVertexFunction(Some(vertex));
    descriptor.setFragmentFunction(Some(fragment));
    // SAFETY: a pipeline has colour attachment 0.
    let colour = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    colour.setPixelFormat(FORMAT);
    if blend {
        colour.setBlendingEnabled(true);
        colour.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
        colour.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        colour.setSourceAlphaBlendFactor(MTLBlendFactor::Zero);
        colour.setDestinationAlphaBlendFactor(MTLBlendFactor::One);
    }
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .map_err(|e| format!("no pipeline: {e}"))
}

/// A texture of this size and format. Its storage is managed, so the CPU writes it and Metal
/// sees to it that the GPU has it, on every Mac.
fn texture(
    device: &Device,
    (width, height): (u32, u32),
    format: MTLPixelFormat,
    usage: MTLTextureUsage,
) -> Option<Retained<Texture>> {
    // SAFETY: a 2D texture of a size that is not 0, without mipmaps.
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format,
            width.max(1) as usize,
            height.max(1) as usize,
            false,
        )
    };
    descriptor.setUsage(usage);
    let storage = if usage.contains(MTLTextureUsage::RenderTarget) {
        MTLStorageMode::Private
    } else if cfg!(target_os = "ios") {
        MTLStorageMode::Shared
    } else {
        MTLStorageMode::Managed
    };
    descriptor.setStorageMode(storage);
    device.newTextureWithDescriptor(&descriptor)
}

/// A place with its top left corner at `origin`, of this size.
fn region(origin: (u32, u32), (width, height): (u32, u32)) -> MTLRegion {
    MTLRegion {
        origin: MTLOrigin { x: origin.0 as usize, y: origin.1 as usize, z: 0 },
        size: MTLSize { width: width as usize, height: height as usize, depth: 1 },
    }
}

/// The viewport of a place whose second number is its top edge.
fn viewport([x, y, w, h]: Place) -> MTLViewport {
    MTLViewport {
        originX: f64::from(x),
        originY: f64::from(y),
        width: f64::from(w),
        height: f64::from(h),
        znear: 0.0,
        zfar: 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uniforms_are_laid_out_as_the_shader_s() {
        // int2 at 0, int at 8, float4 at 16: 32 bytes.
        assert_eq!(size_of::<PictureUniforms>(), 32);
        assert_eq!(std::mem::offset_of!(PictureUniforms, place), 16);
    }

    #[test]
    fn the_shaders_compile_where_there_is_a_gpu() {
        let Some(device) = MTLCreateSystemDefaultDevice() else {
            eprintln!("note: no GPU for Metal, so the shaders were not compiled");
            return;
        };
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), Some(&options()))
            .expect("the shaders compile");
        for name in ["cover", "picture", "overlay", "ui_vert", "ui_frag"] {
            assert!(library.newFunctionWithName(&NSString::from_str(name)).is_some(), "{name}");
        }
    }
}
