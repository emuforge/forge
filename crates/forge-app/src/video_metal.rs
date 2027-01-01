//! The window, its picture and what is over it, with Metal: macOS's own way to draw, which every
//! Mac that runs macOS 12 has. Whoever uses it sees what OpenGL's (`video.rs`) gives: the same
//! functions, the same places ([`crate::place`]) and the same picture.
//!
//! **The console writes its pixels once,** into a buffer that the GPU reads them from
//! ([`Video::map_pixels`]). There are [`FRAMES`] of them, so that the console writes one while
//! the GPU still reads another. Each pixel of the window is the average of the dots under it,
//! weighed by how much of it each covers, as with OpenGL, so dots stay sharp and even at any
//! size. The menu and messages are one image with straight alpha that is blended over the
//! picture, from a texture that is uploaded only when it changes. An interface that comes as a
//! display list is drawn by the GPU (`ui_metal.rs`): alone, over the picture, or in a part of the
//! window ([`Video::set_ui_layer`]). Colours are sRGB, which macOS
//! turns into the screen's own.
//!
//! **Buffers that a core on the GPU shares are not taken yet:** [`Video::sharing`] is `None`, so
//! such a core gives pixels. Every call to Metal goes through Objective-C, so this module allows
//! `unsafe`; most calls are safe in `objc2-metal`, and each one that is not says why it is sound.
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::error::Error;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

use forge_menu::canvas_size;
use objc2::Message;
#[cfg(target_os = "macos")]
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
#[cfg(target_os = "macos")]
use objc2::runtime::AnyObject;
use objc2::runtime::ProtocolObject;
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSView, NSWindowStyleMask};
use objc2_core_foundation::CGSize;
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
use objc2_foundation::NSString;
#[cfg(target_os = "macos")]
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlendFactor, MTLBlitCommandEncoder, MTLBuffer, MTLClearColor, MTLCommandBuffer,
    MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue, MTLCompileOptions,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLFunction, MTLLanguageVersion, MTLLibrary,
    MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
    MTLSamplerMipFilter, MTLSamplerState, MTLScissorRect, MTLSize, MTLStorageMode, MTLStoreAction,
    MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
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
#[cfg(target_os = "macos")]
use crate::screen::{IosurfacePicture, MetalSharedBuffer, MetalSharedPicture};
use crate::screen::{SharedBuffer, SharedPicture, Sharing};
use crate::ui_gpu::{UiFrame, env_forces_software_ui};
use crate::ui_metal::UiMetal;

static NEXT_GPU_EPOCH: AtomicU64 = AtomicU64::new(1);

/// How many pictures can be on their way at once: one that the console writes, one that the GPU
/// draws, and one that waits to be shown.
pub(crate) const FRAMES: usize = 3;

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
// When downscaling (per_pixel > 1.0), uses a fast 2x2 bilinear fetch instead of a 36-tap loop so
// 4x 3D frames stay fast on Retina windows even without IOSurface.
fragment float4 picture(Covered in [[stage_in]], constant Picture &picture [[buffer(0)]],
                        device const uchar4 *dots [[buffer(1)]]) {
    float2 fsize = float2(picture.size);
    float2 per_pixel = fsize / picture.place.zw;
    float2 centre = (in.position.xy - picture.place.xy) * per_pixel;
    if (per_pixel.x > 1.0 || per_pixel.y > 1.0) {
        float2 p = centre - 0.5;
        int2 i0 = clamp(int2(floor(p)), int2(0), picture.size - 1);
        int2 i1 = min(i0 + 1, picture.size - 1);
        float2 f = saturate(p - float2(i0));
        float3 c00 = float3(dots[i0.y * picture.stride + i0.x].rgb);
        float3 c10 = float3(dots[i0.y * picture.stride + i1.x].rgb);
        float3 c01 = float3(dots[i1.y * picture.stride + i0.x].rgb);
        float3 c11 = float3(dots[i1.y * picture.stride + i1.x].rgb);
        float3 c = mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y) / 255.0;
        return float4(c, 1.0);
    }
    float2 low = centre - 0.5 * per_pixel;
    float2 high = centre + 0.5 * per_pixel;
    int2 first = int2(floor(low));
    int2 last = min(int2(floor(high)), first + (MOST - 1));
    if (all(first == last)) {
        int2 at = clamp(first, int2(0), picture.size - 1);
        return float4(float3(dots[at.y * picture.stride + at.x].rgb) / 255.0, 1.0);
    }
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

// Single-sample hardware bilinear filter reading directly from a zero-copy IOSurface-backed RGBA8
// texture: exact area-weighted sharp-bilinear when upscaling (per_pixel <= 1.0) and direct
// hardware bilinear when downscaling (e.g. 4x 3D output into a Retina window).
fragment float4 picture_texture(Covered in [[stage_in]], constant Picture &picture [[buffer(0)]],
                                texture2d<float> dots [[texture(0)]],
                                sampler smooth [[sampler(0)]]) {
    float2 fsize = float2(picture.size);
    float2 per_pixel = fsize / picture.place.zw;
    float2 centre = (in.position.xy - picture.place.xy) * per_pixel;
    float2 low = centre - 0.5 * per_pixel;
    float2 high = centre + 0.5 * per_pixel;
    float2 f = floor(low);
    float2 w1 = clamp((high - (f + 1.0)) / max(per_pixel, float2(1e-6)), 0.0, 1.0);
    float2 sharp_pos = f + 0.5 + w1;
    float2 sample_pos = select(sharp_pos, centre, per_pixel > 1.0);
    float2 uv = clamp(sample_pos / fsize, 0.5 / fsize, 1.0 - 0.5 / fsize);
    return float4(dots.sample(smooth, uv).rgb, 1.0);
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

pub(crate) type Device = ProtocolObject<dyn MTLDevice>;
pub(crate) type Queue = ProtocolObject<dyn MTLCommandQueue>;
pub(crate) type Commands = ProtocolObject<dyn MTLCommandBuffer>;
pub(crate) type Buffer = ProtocolObject<dyn MTLBuffer>;
pub(crate) type Texture = ProtocolObject<dyn MTLTexture>;
pub(crate) type Pipeline = ProtocolObject<dyn MTLRenderPipelineState>;
pub(crate) type Sampler = ProtocolObject<dyn MTLSamplerState>;
pub(crate) type RenderEncoder = ProtocolObject<dyn MTLRenderCommandEncoder>;

/// Something that the GPU reads, with the last commands that read it: it is written again only
/// when they are done.
pub(crate) struct Slot<T: ?Sized> {
    pub(crate) item: Option<Retained<T>>,
    pub(crate) read_by: RefCell<Option<Retained<Commands>>>,
}

impl<T: ?Sized> Slot<T> {
    pub(crate) fn empty() -> Self {
        Self { item: None, read_by: RefCell::new(None) }
    }

    /// Waits until the GPU is done with it.
    pub(crate) fn wait(&mut self) {
        if let Some(commands) = self.read_by.get_mut().take() {
            commands.waitUntilCompleted();
        }
    }
}

/// **A part of the window that shows a view's display list** ([`Video::set_ui_layer`]): drawn into a
/// texture of its own when it changes, which every picture of the game then shows in its place.
struct UiLayer {
    texture: Retained<Texture>,
    size: (u32, u32),
    /// Where it is in the window: `x`, `y` from the top left, width and height.
    place: [i32; 4],
}

/// One imported zero-copy `MTLBuffer` and its `MTLSharedEvent` pair on macOS.
#[cfg(target_os = "macos")]
struct SharedMetalSlot {
    id: u32,
    buffer: Retained<Buffer>,
    size: u64,
    ready: Retained<AnyObject>,
    released: Retained<AnyObject>,
}

/// Queued `MTLSharedEvent` release signal flushed on the next Metal command buffer.
#[cfg(target_os = "macos")]
struct PendingMetalRelease {
    event: Retained<AnyObject>,
    value: u64,
}

/// A cached Metal texture wrapping a shared macOS `IOSurfaceRef`, with GPU completion tracking.
#[cfg(target_os = "macos")]
struct IosurfaceSlot {
    id: u64,
    raw_ptr: usize,
    size: (u32, u32),
    texture: Retained<Texture>,
    read_by: RefCell<Option<Retained<Commands>>>,
}

#[cfg(target_os = "macos")]
impl IosurfaceSlot {
    fn wait(&mut self) {
        if let Some(commands) = self.read_by.get_mut().take() {
            commands.waitUntilCompleted();
        }
    }
}

/// A window with a picture, and perhaps something over it.
pub struct Video {
    device: Retained<Device>,
    queue: Retained<Queue>,
    layer: Retained<CAMetalLayer>,
    picture_pipeline: Retained<Pipeline>,
    #[cfg(target_os = "macos")]
    picture_texture_pipeline: Retained<Pipeline>,
    overlay_pipeline: Retained<Pipeline>,
    layer_pipeline: Retained<Pipeline>,
    /// Draws a view's display list. None where the CPU draws the interface.
    ui: Option<UiMetal>,
    ui_layer: Option<UiLayer>,
    /// Where a view's display list is over every picture ([`Video::set_ui_over`]).
    ui_over: Option<[i32; 4]>,
    last_scale: Cell<f64>,
    gpu_epoch: u64,
    sampler: Retained<Sampler>,
    /// Takes the nearest dot, for what is shown dot for dot.
    nearest: Retained<Sampler>,
    /// The buffers of pixels, and the size of the picture in each.
    pixels: [(Slot<Buffer>, (u32, u32)); FRAMES],
    /// The buffer that is shown.
    shown: usize,
    /// The buffer that the console writes into now, and the size of its picture.
    writing: Option<(usize, (u32, u32))>,
    /// Cached Metal textures wrapping zero-copy macOS `IOSurface` frames.
    #[cfg(target_os = "macos")]
    iosurfaces: Vec<IosurfaceSlot>,
    /// Index into `iosurfaces` when the active picture comes from a zero-copy `IOSurface`.
    #[cfg(target_os = "macos")]
    shown_iosurface: Option<usize>,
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
    overlay_top: bool,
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
    /// Imported zero-copy Metal shared buffers (`VK_EXT_metal_objects`).
    #[cfg(target_os = "macos")]
    metal_shared: Vec<SharedMetalSlot>,
    /// Currently displayed zero-copy Metal shared picture, if active.
    #[cfg(target_os = "macos")]
    metal_shown: Option<MetalSharedPicture>,
    /// One-shot `(buffer_id, ready_value)` wait encoded before the first draw of a new shared frame.
    #[cfg(target_os = "macos")]
    metal_pending_wait: Cell<Option<(u32, u64)>>,
    /// Release signals for replaced Metal shared slots, encoded on the next Metal command buffer.
    #[cfg(target_os = "macos")]
    metal_pending_releases: RefCell<Vec<PendingMetalRelease>>,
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
        let (cover, picture, overlay) =
            (function("cover")?, function("picture")?, function("overlay")?);
        let picture_pipeline = pipeline(&device, &cover, &picture, false)?;
        #[cfg(target_os = "macos")]
        let picture_texture_pipeline = {
            let picture_texture = function("picture_texture")?;
            pipeline(&device, &cover, &picture_texture, false)?
        };
        let overlay_pipeline = pipeline(&device, &cover, &overlay, true)?;
        let layer_pipeline = pipeline(&device, &cover, &overlay, false)?;
        let ui = if env_forces_software_ui() {
            log::info!(target: "video", "the CPU draws the interface");
            None
        } else {
            match UiMetal::new(&device, &queue) {
                Ok(ui) => Some(ui),
                Err(e) => {
                    log::warn!(target: "video", "the CPU draws the interface: {e}");
                    None
                }
            }
        };
        let gpu_epoch = NEXT_GPU_EPOCH.fetch_add(1, Ordering::Relaxed);
        let sampler = sampler(&device, MTLSamplerMinMagFilter::Linear)?;
        let nearest = self::sampler(&device, MTLSamplerMinMagFilter::Nearest)?;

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
            #[cfg(target_os = "macos")]
            picture_texture_pipeline,
            overlay_pipeline,
            layer_pipeline,
            ui,
            ui_layer: None,
            ui_over: None,
            last_scale: Cell::new(0.0),
            gpu_epoch,
            sampler,
            nearest,
            pixels: std::array::from_fn(|_| (Slot::empty(), (0, 0))),
            shown: 0,
            writing: None,
            #[cfg(target_os = "macos")]
            iosurfaces: Vec::new(),
            #[cfg(target_os = "macos")]
            shown_iosurface: None,
            spare: Vec::new(),
            overlays: std::array::from_fn(|_| Slot::empty()),
            overlay_at: 0,
            size,
            overlay_is_on: false,
            overlay_whole: false,
            overlay_top: false,
            shape: None,
            integer: false,
            picture_bounds: None,
            drawable: Cell::new((0, 0)),
            last: RefCell::new(None),
            #[cfg(target_os = "macos")]
            metal_shared: Vec::new(),
            #[cfg(target_os = "macos")]
            metal_shown: None,
            #[cfg(target_os = "macos")]
            metal_pending_wait: Cell::new(None),
            #[cfg(target_os = "macos")]
            metal_pending_releases: RefCell::new(Vec::new()),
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
        #[cfg(target_os = "macos")]
        if let Some(filled) = self.fills_its_desktop() {
            return filled;
        }
        self.window.is_maximized()
    }

    /// Whether a window without the system's borders fills all that the menu bar and the Dock leave.
    /// None for a window with borders, which AppKit answers for. To ask AppKit about one without,
    /// winit gives it borders for a moment: each time the window is resized twice, and says so.
    #[cfg(target_os = "macos")]
    fn fills_its_desktop(&self) -> Option<bool> {
        let RawWindowHandle::AppKit(handle) = self.window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: it is the view of `window`, on the main thread, as winit's event loop is.
        let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
        let window = view.window()?;
        if window.styleMask().contains(NSWindowStyleMask::Titled) {
            return None;
        }
        let (has, all) = (window.frame(), window.screen()?.visibleFrame());
        let near = |a: f64, b: f64| (a - b).abs() < 1.0;
        Some(
            near(has.origin.x, all.origin.x)
                && near(has.origin.y, all.origin.y)
                && near(has.size.width, all.size.width)
                && near(has.size.height, all.size.height),
        )
    }

    /// Toggles maximized state on the desktop window and returns the new state.
    pub fn toggle_maximize(&self) -> bool {
        let next = !self.is_maximized();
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

    /// **Puts the image over the picture over a view's list too** ([`Video::set_ui_over`]) and its
    /// layer: a window's title bar is, and the controls for fingers are under them.
    pub fn set_overlay_top(&mut self, top: bool) {
        self.overlay_top = top;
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
        #[cfg(target_os = "macos")]
        if let Some(prev) = self.metal_shown.take() {
            self.metal_pending_wait.set(None);
            self.queue_metal_release(prev);
            self.flush_metal_releases();
        }
        self.pixels[at].1 = size;
        self.shown = at;
        #[cfg(target_os = "macos")]
        {
            self.shown_iosurface = None;
        }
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

    /// Releases every zero-copy shared Metal buffer and IOSurface wrapper from an ended session.
    pub(crate) fn clear_shared(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.release_all_metal_shared();
            self.shown_iosurface = None;
            for slot in &mut self.iosurfaces {
                slot.wait();
            }
            self.iosurfaces.clear();
        }
    }

    /// Returns the Metal `MTLDevice.registryID` for GPU identity checks.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub(crate) fn metal_device_registry_id(&self) -> u64 {
        // SAFETY: `self.device` is a valid `id<MTLDevice>`.
        unsafe { msg_send![&*self.device, registryID] }
    }

    /// Imports a ring of zero-copy `MTLBuffer` + `MTLSharedEvent` handles
    /// exported from MoltenVK (`VK_EXT_metal_objects`).
    #[cfg(target_os = "macos")]
    pub(crate) fn import_metal(&mut self, buffers: Vec<MetalSharedBuffer>) -> Result<(), String> {
        self.release_all_metal_shared();
        let expected_reg = self.metal_device_registry_id();
        let mut imported = Vec::with_capacity(buffers.len());
        for raw in buffers {
            // SAFETY: Caller's `MetalSharedBuffer::from_raw` contract guarantees
            // live `MTLBuffer` and `MTLSharedEvent` Objective-C handles.
            let buffer: Retained<Buffer> =
                unsafe { Retained::retain(raw.mtl_buffer.as_ptr().cast()) }
                    .ok_or_else(|| "null MTLBuffer pointer".to_owned())?;
            let ready: Retained<AnyObject> = unsafe { Retained::retain(raw.ready.as_ptr().cast()) }
                .ok_or_else(|| "null ready MTLSharedEvent pointer".to_owned())?;
            let released: Retained<AnyObject> =
                unsafe { Retained::retain(raw.released.as_ptr().cast()) }
                    .ok_or_else(|| "null released MTLSharedEvent pointer".to_owned())?;
            // SAFETY: `buffer` is a valid `id<MTLBuffer>` whose `device` is an `id<MTLDevice>`.
            let buf_dev: *mut AnyObject = unsafe { msg_send![&*buffer, device] };
            let buf_reg: u64 = if buf_dev.is_null() {
                0
            } else {
                // SAFETY: `buf_dev` is a non-null `id<MTLDevice>`.
                unsafe { msg_send![buf_dev, registryID] }
            };
            if buf_reg != expected_reg {
                return Err("shared Metal buffer belongs to a different Metal device".into());
            }
            if (buffer.length() as u64) < raw.size {
                return Err(format!(
                    "shared Metal buffer {} is {} bytes, smaller than declared {}",
                    raw.id,
                    buffer.length(),
                    raw.size
                ));
            }
            imported.push(SharedMetalSlot { id: raw.id, buffer, size: raw.size, ready, released });
        }
        self.metal_shared = imported;
        Ok(())
    }

    /// Selects one zero-copy shared Metal picture for subsequent draws.
    #[cfg(target_os = "macos")]
    pub(crate) fn show_metal(&mut self, picture: MetalSharedPicture) -> Result<(), String> {
        let (w, h) = picture.size;
        if w == 0
            || h == 0
            || picture.stride < w * 4
            || !picture.stride.is_multiple_of(4)
            || !picture.offset.is_multiple_of(4)
        {
            return Err("invalid Metal shared picture geometry".into());
        }
        let end = u64::from(picture.offset)
            .saturating_add(u64::from(picture.stride).saturating_mul(u64::from(h)));
        let Some(slot) = self.metal_shared.iter().find(|s| s.id == picture.id) else {
            return Err(format!("Metal shared buffer {} was never imported", picture.id));
        };
        if end > slot.size {
            return Err(format!(
                "Metal shared picture ({w}x{h}, stride {}) overflows buffer {} ({} bytes)",
                picture.stride, picture.id, slot.size
            ));
        }
        if let Some(prev) = self.metal_shown
            && (prev.id != picture.id || prev.released_value != picture.released_value)
        {
            self.queue_metal_release(prev);
        }
        self.shown_iosurface = None;
        self.metal_shown = Some(picture);
        self.metal_pending_wait.set(Some((picture.id, picture.ready_value)));
        self.size = picture.size;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn queue_metal_release(&self, pic: MetalSharedPicture) {
        if let Some(slot) = self.metal_shared.iter().find(|s| s.id == pic.id) {
            self.metal_pending_releases.borrow_mut().push(PendingMetalRelease {
                event: slot.released.clone(),
                value: pic.released_value,
            });
        }
    }

    #[cfg(target_os = "macos")]
    fn encode_metal_wait(&self, commands: &Commands) {
        if let Some((id, val)) = self.metal_pending_wait.take()
            && let Some(slot) = self.metal_shared.iter().find(|s| s.id == id)
        {
            // SAFETY: `commands` has no active encoder and `slot.ready` is a valid `id<MTLSharedEvent>`.
            unsafe {
                let () = msg_send![commands, encodeWaitForEvent: &*slot.ready, value: val];
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn encode_metal_releases(&self, commands: &Commands) {
        let mut pending = self.metal_pending_releases.borrow_mut();
        for rel in pending.drain(..) {
            // SAFETY: `commands` has no active encoder and `rel.event` is a valid `id<MTLSharedEvent>`.
            unsafe {
                let () = msg_send![commands, encodeSignalEvent: &*rel.event, value: rel.value];
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn flush_metal_releases(&self) {
        if self.metal_pending_releases.borrow().is_empty() {
            return;
        }
        autoreleasepool(|_| {
            if let Some(commands) = self.queue.commandBuffer() {
                self.encode_metal_releases(&commands);
                commands.commit();
                self.last.replace(Some(commands));
            }
        });
    }

    #[cfg(target_os = "macos")]
    fn release_all_metal_shared(&mut self) {
        if let Some(shown) = self.metal_shown.take() {
            self.queue_metal_release(shown);
        }
        self.metal_pending_wait.set(None);
        self.flush_metal_releases();
        self.metal_shared.clear();
    }

    /// Shows a zero-copy macOS `IOSurface` frame by wrapping it once into a Metal `MTLTexture`
    /// (`newTextureWithDescriptor:iosurface:plane:`) with zero CPU pixel copies.
    #[cfg(target_os = "macos")]
    pub(crate) fn show_iosurface(
        &mut self,
        id: u64,
        picture: IosurfacePicture,
    ) -> Result<(), String> {
        let (width, height) = picture.size;
        if width == 0 || height == 0 {
            return Err("IOSurface picture has zero dimensions".into());
        }
        let Some(non_null) = NonNull::new(picture.iosurface.cast::<IOSurfaceRef>()) else {
            return Err("IOSurface picture has null IOSurfaceRef".into());
        };
        let raw_ptr = non_null.as_ptr() as usize;

        if let Some(prev) = self.metal_shown.take() {
            self.metal_pending_wait.set(None);
            self.queue_metal_release(prev);
            self.flush_metal_releases();
        }

        if let Some(idx) = self.iosurfaces.iter().position(|slot| {
            slot.id == id && slot.raw_ptr == raw_ptr && slot.size == (width, height)
        }) {
            self.shown_iosurface = Some(idx);
            self.size = (width, height);
            return Ok(());
        }

        // SAFETY: `width` and `height` are positive, and `RGBA` is a valid 2D Metal pixel format.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                RGBA,
                width as usize,
                height as usize,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        #[cfg(target_arch = "aarch64")]
        descriptor.setStorageMode(MTLStorageMode::Shared);
        #[cfg(not(target_arch = "aarch64"))]
        descriptor.setStorageMode(MTLStorageMode::Managed);

        // SAFETY: Caller guarantees `picture.iosurface` is a live `IOSurfaceRef` valid until
        // `wait_iosurface(id)` returns (or until `show_iosurface` returns when `id == 0`).
        let surface_ref: &IOSurfaceRef = unsafe { non_null.as_ref() };
        let texture = self
            .device
            .newTextureWithDescriptor_iosurface_plane(&descriptor, surface_ref, 0)
            .ok_or_else(|| "Metal failed to wrap IOSurface as MTLTexture".to_owned())?;

        if let Some(idx) = self.iosurfaces.iter().position(|slot| slot.id == id) {
            self.iosurfaces[idx].wait();
            self.iosurfaces[idx] = IosurfaceSlot {
                id,
                raw_ptr,
                size: (width, height),
                texture,
                read_by: RefCell::new(None),
            };
            self.shown_iosurface = Some(idx);
        } else {
            // Keep cache bounded if a core rotates non-zero slot IDs after resizing.
            if self.iosurfaces.len() >= 8 {
                for slot in &mut self.iosurfaces {
                    slot.wait();
                }
                self.iosurfaces.clear();
            }
            self.iosurfaces.push(IosurfaceSlot {
                id,
                raw_ptr,
                size: (width, height),
                texture,
                read_by: RefCell::new(None),
            });
            self.shown_iosurface = Some(self.iosurfaces.len() - 1);
        }
        self.size = (width, height);
        Ok(())
    }

    /// Waits for Metal to finish sampling `IOSurface` slot `id` (or all slots when `id == 0`,
    /// also releasing cached `MTLTexture` wrappers so the core can destroy/resize its ring).
    #[cfg(target_os = "macos")]
    pub(crate) fn wait_iosurface(&mut self, id: u64) {
        if id == 0 {
            for slot in &mut self.iosurfaces {
                slot.wait();
            }
            self.iosurfaces.clear();
            self.shown_iosurface = None;
            return;
        }
        if let Some(slot) = self.iosurfaces.iter_mut().find(|s| s.id == id) {
            slot.wait();
        }
    }

    /// **Keeps a view's display list, which every picture of the game has over it** from now on, in
    /// the part of the window at `place` (`x`, `y` from the top left, width and height), whose size
    /// is the frame's; `None` takes it away. Its instances and textures are uploaded here, once.
    /// Returns `false` where the GPU does not draw the interface.
    pub fn set_ui_over(&mut self, frame: Option<&UiFrame>, place: [i32; 4]) -> bool {
        self.ui_over = None;
        let Some(frame) = frame else { return true };
        let Some(ui) = &mut self.ui else { return false };
        autoreleasepool(|_| ui.keep(frame));
        self.ui_over = Some(place);
        true
    }

    /// Uploads a frame's textures and draws nothing: what [`Video::set_ui_over`] keeps shows them
    /// from the next picture on. Returns `false` where the GPU does not draw the interface.
    pub fn update_ui_textures(&mut self, frame: &UiFrame) -> bool {
        let Some(ui) = &mut self.ui else { return false };
        autoreleasepool(|_| ui.take_textures(frame));
        true
    }

    /// Returns `true` when Metal GPU acceleration is enabled for 2D UI rendering.
    #[must_use]
    pub fn is_gpu_accelerated(&self) -> bool {
        self.ui.is_some()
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
    pub fn draw_ui_over(&mut self, frame: &UiFrame) -> bool {
        self.draw_ui_inner(frame, true)
    }

    /// **Draws a view's display list into a part of the window on the GPU**, where it shows over
    /// every picture of the game from now on, above the image over the picture; `None` takes it
    /// away. It is drawn here, once, when the list changed: the game's pictures only show it.
    /// `place` is `x`, `y` from the top left, width and height, in the window's pixels, and the
    /// frame's size is the place's. Returns `false` where the GPU does not draw the interface.
    pub fn set_ui_layer(&mut self, frame: Option<&UiFrame>, place: [i32; 4]) -> bool {
        let Some(frame) = frame else {
            self.ui_layer = None;
            return true;
        };
        let Some(ui) = &mut self.ui else { return false };
        let size = frame.size;
        if size.0 == 0 || size.1 == 0 {
            return false;
        }
        autoreleasepool(|_| {
            if self.ui_layer.as_ref().is_none_or(|layer| layer.size != size) {
                let usage = MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead;
                self.ui_layer = texture(&self.device, size, FORMAT, usage).map(|texture| UiLayer {
                    texture,
                    size,
                    place,
                });
            }
            let Some(layer) = &mut self.ui_layer else { return false };
            layer.place = place;
            ui.take(frame);
            let Some(commands) = self.queue.commandBuffer() else { return false };
            let Some(encoder) = pass(&commands, &layer.texture, frame.clear) else { return false };
            ui.encode(&commands, &encoder, size);
            encoder.endEncoding();
            commands.commit();
            self.last.replace(Some(commands));
            true
        })
    }

    fn draw_ui_inner(&mut self, frame: &UiFrame, over_picture: bool) -> bool {
        let Some(ui) = &mut self.ui else { return false };
        // Its textures are kept even where there is no window to draw in now: they come only once.
        autoreleasepool(|_| ui.take(frame));
        let window = self.window_size();
        if window.width == 0 || window.height == 0 {
            return true;
        }
        self.resize(window.width, window.height);
        autoreleasepool(|_| {
            let Some(ui) = &self.ui else { return };
            let Some(drawable) = self.layer.nextDrawable() else { return };
            let Some(commands) = self.queue.commandBuffer() else { return };
            let target = drawable.texture();
            let size = (target.width() as u32, target.height() as u32);
            let clear = if over_picture { [0, 0, 0, 255] } else { frame.clear };
            #[cfg(target_os = "macos")]
            if over_picture {
                self.encode_metal_wait(&commands);
            }
            let Some(encoder) = pass(&commands, &target, clear) else { return };
            if over_picture {
                self.encode_picture(&commands, &encoder, self.picture_place(size.0, size.1), size);
            }
            ui.encode(&commands, &encoder, size);
            encoder.endEncoding();
            #[cfg(target_os = "macos")]
            self.encode_metal_releases(&commands);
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
            #[cfg(target_os = "macos")]
            self.flush_metal_releases();
            return;
        }
        self.resize(window.width, window.height);
        autoreleasepool(|_| {
            let Some(drawable) = self.layer.nextDrawable() else {
                #[cfg(target_os = "macos")]
                self.flush_metal_releases();
                return;
            };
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
        let place = if self.ui_over.is_some() {
            [0, 0, size.0 as i32, size.1 as i32]
        } else if self.overlay_is_on {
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
    /// if `overlay` a view's list, the image over the picture and a view's layer, where there are
    /// any. The image is over the layer too where there is a list. It has the view's bar itself
    /// where there is none, and then the layer is over it.
    fn encode(
        &self,
        commands: &Commands,
        target: &Texture,
        size: (u32, u32),
        picture: Option<Place>,
        overlay: bool,
    ) {
        #[cfg(target_os = "macos")]
        if picture.is_some() {
            self.encode_metal_wait(commands);
        }
        let Some(encoder) = pass(commands, target, [0, 0, 0, 255]) else { return };
        if let Some(place) = picture {
            self.encode_picture(commands, &encoder, place, size);
        }
        if overlay {
            let over = self.ui_over.zip(self.ui.as_ref());
            let top = over.is_some() && self.overlay_top;
            if !top {
                self.encode_overlay(commands, &encoder, size);
            }
            if let Some((place, ui)) = over {
                ui.encode_kept(commands, &encoder, place, size);
                whole_target(&encoder, size);
            }
            if let Some(layer) = &self.ui_layer {
                encoder.setRenderPipelineState(&self.layer_pipeline);
                image_in(&encoder, &layer.texture, &self.nearest, layer.place);
            }
            if top {
                self.encode_overlay(commands, &encoder, size);
            }
        }
        encoder.endEncoding();
        #[cfg(target_os = "macos")]
        self.encode_metal_releases(commands);
    }

    /// Draws the image over the picture, if there is one.
    fn encode_overlay(&self, commands: &Commands, encoder: &RenderEncoder, size: (u32, u32)) {
        let slot = &self.overlays[self.overlay_at];
        let Some(image) = slot.item.as_ref().filter(|_| self.overlay_is_on) else { return };
        let place = self.overlay_place(size.0, size.1);
        let [x, _, w, h] = place;
        encoder.setRenderPipelineState(&self.overlay_pipeline);
        image_in(encoder, image, &self.sampler, [x, top(place, size.1), w, h]);
        slot.read_by.replace(Some(commands.retain()));
    }

    /// Draws the console's picture into this place of a target of this size.
    fn encode_picture(
        &self,
        commands: &Commands,
        encoder: &RenderEncoder,
        place: Place,
        size: (u32, u32),
    ) {
        let [x, _, w, h] = place;
        if w <= 0 || h <= 0 {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(pic) = self.metal_shown
            && let Some(slot) = self.metal_shared.iter().find(|s| s.id == pic.id)
        {
            let (pw, ph) = pic.size;
            if pw == 0 || ph == 0 {
                return;
            }
            let y = top(place, size.1);
            let uniforms = PictureUniforms {
                size: [pw as i32, ph as i32],
                stride: (pic.stride / 4) as i32,
                _pad: 0,
                place: [x as f32, y as f32, w as f32, h as f32],
            };
            encoder.setRenderPipelineState(&self.picture_pipeline);
            encoder.setViewport(viewport([x, y, w, h]));
            // SAFETY: `uniforms` matches `Picture` in `SHADERS`; `slot.buffer` was
            // bounds-checked in `show_metal` and synchronized via `MTLSharedEvent`.
            unsafe {
                encoder.setFragmentBytes_length_atIndex(
                    NonNull::from(&uniforms).cast::<c_void>(),
                    size_of::<PictureUniforms>(),
                    0,
                );
                encoder.setFragmentBuffer_offset_atIndex(
                    Some(&slot.buffer),
                    pic.offset as usize,
                    1,
                );
                encoder.drawPrimitives_vertexStart_vertexCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                );
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(idx) = self.shown_iosurface
            && let Some(slot) = self.iosurfaces.get(idx)
        {
            let (width, height) = slot.size;
            if width == 0 || height == 0 {
                return;
            }
            let y = top(place, size.1);
            let uniforms = PictureUniforms {
                size: [width as i32, height as i32],
                stride: width as i32,
                _pad: 0,
                place: [x as f32, y as f32, w as f32, h as f32],
            };
            encoder.setRenderPipelineState(&self.picture_texture_pipeline);
            encoder.setViewport(viewport([x, y, w, h]));
            // SAFETY: `uniforms` matches `Picture` in `SHADERS`; `slot.texture` wraps a live
            // `IOSurfaceRef` kept valid by the caller until `wait_iosurface` completes (`read_by`).
            unsafe {
                encoder.setFragmentBytes_length_atIndex(
                    NonNull::from(&uniforms).cast::<c_void>(),
                    size_of::<PictureUniforms>(),
                    0,
                );
                encoder.setFragmentTexture_atIndex(Some(&slot.texture), 0);
                encoder.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
                encoder.drawPrimitives_vertexStart_vertexCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                );
            }
            slot.read_by.replace(Some(commands.retain()));
            return;
        }
        let (pixels, (width, height)) = &self.pixels[self.shown];
        let Some(dots) = &pixels.item else { return };
        if *width == 0 || *height == 0 {
            return;
        }
        let y = top(place, size.1);
        let uniforms = PictureUniforms {
            size: [*width as i32, *height as i32],
            stride: *width as i32,
            _pad: 0,
            place: [x as f32, y as f32, w as f32, h as f32],
        };
        encoder.setRenderPipelineState(&self.picture_pipeline);
        encoder.setViewport(viewport([x, y, w, h]));
        // SAFETY: the uniforms are `Picture` of the shader, which Metal copies now. The buffer has
        // a picture of `width` by `height` dots, which is all that the shader reads, and it is not
        // written until these commands are done (`read_by`).
        unsafe {
            encoder.setFragmentBytes_length_atIndex(
                NonNull::from(&uniforms).cast::<c_void>(),
                size_of::<PictureUniforms>(),
                0,
            );
            encoder.setFragmentBuffer_offset_atIndex(Some(dots), 0, 1);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, 4);
        }
        pixels.read_by.replace(Some(commands.retain()));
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

#[cfg(target_os = "macos")]
impl Drop for Video {
    fn drop(&mut self) {
        self.release_all_metal_shared();
    }
}

/// What the image over the picture has: four bytes for each dot, red first.
const RGBA: MTLPixelFormat = MTLPixelFormat::RGBA8Unorm;

/// The language of [`SHADERS`]: 2.3, which macOS 11 and later have.
pub(crate) fn options() -> Retained<MTLCompileOptions> {
    let options = MTLCompileOptions::new();
    options.setLanguageVersion(MTLLanguageVersion::Version2_3);
    options
}

/// Begins to draw into all of `target`, which is this colour first.
pub(crate) fn pass(
    commands: &Commands,
    target: &Texture,
    clear: [u8; 4],
) -> Option<Retained<RenderEncoder>> {
    let pass = MTLRenderPassDescriptor::renderPassDescriptor();
    // SAFETY: a render pass has colour attachment 0.
    let colour = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
    colour.setTexture(Some(target));
    colour.setLoadAction(MTLLoadAction::Clear);
    colour.setStoreAction(MTLStoreAction::Store);
    let [red, green, blue, _] = clear.map(|c| f64::from(c) / 255.0);
    colour.setClearColor(MTLClearColor { red, green, blue, alpha: 1.0 });
    commands.renderCommandEncoderWithDescriptor(&pass)
}

/// Takes away the clip that a view's list has left.
fn whole_target(encoder: &RenderEncoder, (width, height): (u32, u32)) {
    encoder.setScissorRect(MTLScissorRect {
        x: 0,
        y: 0,
        width: width as usize,
        height: height as usize,
    });
}

/// Draws all of a texture into this place, whose second number is its top edge, with the pipeline
/// that is set ([`Video::overlay_pipeline`] or [`Video::layer_pipeline`]).
fn image_in(encoder: &RenderEncoder, image: &Texture, sampler: &Sampler, place: Place) {
    encoder.setViewport(viewport(place));
    // SAFETY: the texture and sampler are the shader's. Metal keeps both until the commands are
    // done.
    unsafe {
        encoder.setFragmentTexture_atIndex(Some(image), 0);
        encoder.setFragmentSamplerState_atIndex(Some(sampler), 0);
        encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, 4);
    }
}

/// Reads a texture between its edges, and between its smaller copies where it has them.
pub(crate) fn sampler(
    device: &Device,
    filter: MTLSamplerMinMagFilter,
) -> Result<Retained<Sampler>, String> {
    let descriptor = MTLSamplerDescriptor::new();
    descriptor.setMinFilter(filter);
    descriptor.setMagFilter(filter);
    descriptor.setMipFilter(MTLSamplerMipFilter::Linear);
    descriptor.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
    descriptor.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
    device
        .newSamplerStateWithDescriptor(&descriptor)
        .ok_or_else(|| "Metal gave no sampler".to_owned())
}

/// A pipeline that draws into the window's format, blending with straight alpha if `blend`. The
/// window's own alpha stays as it is.
pub(crate) fn pipeline(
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
    size: (u32, u32),
    format: MTLPixelFormat,
    usage: MTLTextureUsage,
) -> Option<Retained<Texture>> {
    texture_with_copies(device, size, format, usage, false)
}

/// As [`texture`], and with room for its smaller copies (mipmaps) if `copies`.
pub(crate) fn texture_with_copies(
    device: &Device,
    (width, height): (u32, u32),
    format: MTLPixelFormat,
    usage: MTLTextureUsage,
    copies: bool,
) -> Option<Retained<Texture>> {
    // SAFETY: a 2D texture of a size that is not 0.
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format,
            width.max(1) as usize,
            height.max(1) as usize,
            copies,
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
pub(crate) fn region(origin: (u32, u32), (width, height): (u32, u32)) -> MTLRegion {
    MTLRegion {
        origin: MTLOrigin { x: origin.0 as usize, y: origin.1 as usize, z: 0 },
        size: MTLSize { width: width as usize, height: height as usize, depth: 1 },
    }
}

/// The viewport of a place whose second number is its top edge.
pub(crate) fn viewport([x, y, w, h]: Place) -> MTLViewport {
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
        for name in ["cover", "picture", "picture_texture", "overlay"] {
            assert!(library.newFunctionWithName(&NSString::from_str(name)).is_some(), "{name}");
        }
    }
}
