//! The window, its picture and what is over it, with OpenGL.
//!
//! **The picture is drawn in one pass** from where it is: a texture that the console's pixels
//! were uploaded to straight from the driver's memory ([`Video::map_pixels`]), or a buffer that a
//! core on the GPU shares ([`Video::import`]), which is never copied. Each pixel of the window is
//! the average of the dots under it, weighed by how much of it each covers. So a dot's edge is
//! blended over at most one pixel, and dots stay sharp and even at any size; a picture that is
//! larger than its place is made smaller without leaving dots out. The menu and messages are one
//! image with straight alpha that is blended over it, as in xbemu, and that is uploaded only when
//! it changes. Every call to OpenGL is `unsafe`, so this module allows it. macOS has no OpenGL
//! ES and has deprecated OpenGL, so it draws with Metal instead (`video_metal.rs`).
#![allow(unsafe_code)]
// On Android, `Backend` only has the `Gl` variant (`Soft` is desktop-only), so
// `let Backend::Gl(...) = ... else { ... }` matches irrefutably there.
#![cfg_attr(target_os = "android", allow(irrefutable_let_patterns))]

#[cfg(not(target_os = "android"))]
use std::cell::RefCell;
use std::error::Error;
use std::num::NonZeroU32;
#[cfg(not(target_os = "android"))]
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use forge_menu::canvas_size;
use glow::HasContext;
use glutin::config::{Config, ConfigTemplateBuilder};
use glutin::context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext, Version};
use glutin::display::GetGlDisplay;
use glutin::prelude::*;
use glutin::surface::{Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
#[cfg(not(target_os = "android"))]
use glutin_winit::DisplayBuilder;
#[cfg(not(target_os = "android"))]
use winit::dpi::LogicalSize;
use winit::dpi::PhysicalSize;
#[cfg(not(target_os = "android"))]
use winit::event_loop::ActiveEventLoop;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(not(target_os = "android"))]
use winit::window::{Fullscreen, Window, WindowAttributes};

/// The window the picture is in: winit's (`Arc<Window>` so `softbuffer` can share it), or on
/// Android the activity's own, which the app drives without winit (`standalone/android.rs`).
#[cfg(not(target_os = "android"))]
type HostWindow = Arc<Window>;
#[cfg(target_os = "android")]
type HostWindow = ndk::native_window::NativeWindow;

use crate::picture::{FROM_TEXTURE, PICTURE, VERTEX};
use crate::place::{Place, bytes, dot_at, place, place_in_bounds, place_integer, place_overlay};
#[cfg(unix)]
use crate::screen::SharedBuffer;
use crate::screen::{SharedPicture, Sharing};
use crate::ui_gl::UiGl;
use crate::ui_gpu::{UiFrame, env_forces_software_ui, is_software_renderer};

#[cfg(any(target_os = "android", target_os = "linux"))]
#[cfg_attr(target_os = "linux", path = "video/dmabuf.rs")]
mod hardware;

static NEXT_GPU_EPOCH: AtomicU64 = AtomicU64::new(1);

#[cfg(not(target_os = "android"))]
fn env_no_gl() -> bool {
    crate::ui_gpu::is_software_only()
        || std::env::var("EMUFORGE_NO_GL")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

/// Draws a texture over the whole viewport.
const OVERLAY: &str = "
in vec2 at;
out vec4 color;
uniform sampler2D image;
void main() { color = texture(image, at); }";

/// Draws a texture that OpenGL drew itself (its first row at the bottom) over the whole viewport.
const LAYER: &str = "
in vec2 at;
out vec4 color;
uniform sampler2D image;
void main() { color = texture(image, vec2(at.x, 1.0 - at.y)); }";

/// **A part of the window that the GPU draws a view's display list into** ([`Video::set_ui_layer`]):
/// drawn into a texture of its own when it changes, which every picture of the game then shows
/// in its place.
struct UiLayer {
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
    size: (u32, u32),
    /// Where it is in the window: `x`, `y` from the top left, width and height.
    place: [i32; 4],
}

/// Dots from a texture buffer: `first` is the top left dot's texel, and `stride` the texels from
/// one row to the next.
#[cfg(unix)]
const FROM_BUFFER: &str = "
uniform highp samplerBuffer image;
uniform int first;
uniform int stride;
vec4 fetch(ivec2 at) { return texelFetch(image, first + at.y * stride + at.x); }";

/// A program that draws the picture, with where its uniforms are.
struct PictureProgram {
    program: glow::Program,
    size: Option<glow::UniformLocation>,
    place: Option<glow::UniformLocation>,
    #[cfg(unix)]
    first: Option<glow::UniformLocation>,
    #[cfg(unix)]
    stride: Option<glow::UniformLocation>,
}

/// Where the picture that is shown comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// The texture of pixels.
    Pixels,
    /// A shared buffer, by its place in the list, with its first texel and the texels in a row.
    #[cfg(unix)]
    Shared { at: usize, first: i32, stride: i32 },
    /// The picture in a decoder's memory that [`GlState::hardware`] has.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    Hardware,
}

/// The memory that a console writes its pixels into now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mapped {
    /// The driver's, for a picture of this size.
    Driver((u32, u32)),
    /// Ordinary memory, where the driver could not give its own.
    Memory((u32, u32)),
}

/// OpenGL / OpenGL ES presentation state (GPU fast path + hardware-accelerated UI).
struct GlState {
    gl: glow::Context,
    /// The last pixels, and the size that it has.
    pixels: glow::Texture,
    pixels_size: (u32, u32),
    /// The driver's memory that pixels are written into, and from which the GPU copies them.
    upload: glow::Buffer,
    mapped: Option<Mapped>,
    overlay: glow::Texture,
    overlay_tex_size: (u32, u32),
    overlay_upload: glow::Buffer,
    overlay_program: glow::Program,
    from_texture: PictureProgram,
    /// For shared buffers, when OpenGL can import them.
    #[cfg(unix)]
    from_buffer: Option<PictureProgram>,
    #[cfg(unix)]
    interop: Option<interop::Interop>,
    #[cfg(unix)]
    imported: Vec<interop::Imported>,
    /// The shared buffer that is shown now, which is released when anything else is.
    #[cfg(unix)]
    holding: Option<usize>,
    #[cfg(any(target_os = "android", target_os = "linux"))]
    hardware: Option<hardware::Hardware>,
    /// Nothing is in it, but OpenGL asks for one.
    vertices: glow::VertexArray,
    /// Instanced 2D GPU UI renderer (disabled when running on software GL like `llvmpipe`).
    ui_gl: Option<UiGl>,
    /// A view's display list in a part of the window, over the game ([`Video::set_ui_layer`]).
    ui_layer: Option<UiLayer>,
    layer_program: glow::Program,
    /// Where a view's display list is over every picture ([`Video::set_ui_over`]).
    ui_over: Option<[i32; 4]>,
    gpu_accelerated: bool,
    gpu_epoch: u64,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
}

impl Drop for GlState {
    fn drop(&mut self) {
        if let Some(ui) = &mut self.ui_gl {
            // SAFETY: this GL context is current while `GlState` is dropped.
            unsafe { ui.destroy(&self.gl) };
        }
        if let Some(layer) = self.ui_layer.take() {
            // SAFETY: as above.
            unsafe {
                self.gl.delete_framebuffer(layer.framebuffer);
                self.gl.delete_texture(layer.texture);
            }
        }
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if let Some(hardware) = self.hardware.take() {
            // SAFETY: as above.
            unsafe { hardware.delete(&self.gl) };
        }
        #[cfg(target_os = "android")]
        if let Err(e) = self.context.make_not_current_in_place() {
            log::warn!(target: "video", "cannot let the window go: {e}");
        }
    }
}

/// Pure CPU `softbuffer` window fallback for GPU-less Linux/Windows systems (zero OpenGL / llvmpipe).
#[cfg(not(target_os = "android"))]
struct SoftState {
    _context: softbuffer::Context<Arc<Window>>,
    surface: RefCell<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    surface_size: std::cell::Cell<(u32, u32)>,
    mapped_size: Option<(u32, u32)>,
    overlay_rgba: Vec<u8>,
    overlay_size: (u32, u32),
}

enum Backend {
    Gl(Box<GlState>),
    #[cfg(not(target_os = "android"))]
    Soft(Box<SoftState>),
}

/// A window with a picture, and perhaps something over it.
pub struct Video {
    /// The picture's size.
    size: (u32, u32),
    source: Source,
    /// Pixels that go the long way, when the driver gave no memory or in software fallback mode.
    spare: Vec<u8>,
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
    backend: Backend,
    /// The window. It is dropped last, as the backend uses it.
    window: HostWindow,
}

impl Video {
    /// Opens a window for pictures of this size, with standard system decorations.
    #[cfg(not(target_os = "android"))]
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
    #[cfg(not(target_os = "android"))]
    pub fn new_decorated(
        events: &ActiveEventLoop,
        title: &str,
        size: (u32, u32),
        fullscreen: bool,
        decorated: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let (init_w, init_h) = crate::shell::initial_window_size().unwrap_or((960, 720));
        let mut attributes = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(init_w, init_h))
            .with_decorations(decorated)
            .with_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
        // The desktop knows the window by the app's id, and X11 and Windows show its icon.
        if let Some(app) = crate::desktop::app() {
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                use winit::platform::wayland::WindowAttributesExtWayland;
                use winit::platform::x11::WindowAttributesExtX11;
                attributes = WindowAttributesExtWayland::with_name(attributes, app.id, app.id);
                attributes = WindowAttributesExtX11::with_name(attributes, app.id, app.id);
            }
            let icon = crate::desktop::icon_rgba()
                .and_then(|(rgba, (w, h))| winit::window::Icon::from_rgba(rgba, w, h).ok());
            attributes = attributes.with_window_icon(icon);
            let _ = app;
        }
        if !env_no_gl() {
            match DisplayBuilder::new().with_window_attributes(Some(attributes.clone())).build(
                events,
                ConfigTemplateBuilder::new(),
                |mut all| all.next().expect("glutin gives at least one configuration"),
            ) {
                Ok((Some(window), config)) => {
                    let window = Arc::new(window);
                    let handle = window.window_handle()?.as_raw();
                    let inner = window.inner_size();
                    match Self::in_window(&config, handle, inner, size, window) {
                        Ok(video) => return Ok(video),
                        Err(e) => {
                            log::warn!(
                                target: "video",
                                "OpenGL init failed ({e}); falling back to software window (softbuffer)"
                            );
                        }
                    }
                }
                Ok((None, _)) => {
                    log::warn!(
                        target: "video",
                        "OpenGL display gave no window; falling back to software window (softbuffer)"
                    );
                }
                Err(e) => {
                    log::warn!(
                        target: "video",
                        "OpenGL unavailable ({e}); falling back to software window (softbuffer)"
                    );
                }
            }
        }
        Self::in_software_window(events, attributes, size)
    }

    /// Opens a pure-CPU software window using `softbuffer` (zero OpenGL / llvmpipe required).
    #[cfg(not(target_os = "android"))]
    fn in_software_window(
        events: &ActiveEventLoop,
        attributes: WindowAttributes,
        size: (u32, u32),
    ) -> Result<Self, Box<dyn Error>> {
        let window = Arc::new(events.create_window(attributes)?);
        let context = softbuffer::Context::new(window.clone())
            .map_err(|e| format!("softbuffer context: {e}"))?;
        let surface = softbuffer::Surface::new(&context, window.clone())
            .map_err(|e| format!("softbuffer surface: {e}"))?;
        log::info!(target: "video", "using software window fallback (softbuffer, no OpenGL)");
        Ok(Self {
            size,
            source: Source::Pixels,
            spare: vec![0; bytes(size)],
            overlay_is_on: false,
            overlay_whole: false,
            overlay_top: false,
            shape: None,
            integer: false,
            picture_bounds: None,
            backend: Backend::Soft(Box::new(SoftState {
                _context: context,
                surface: RefCell::new(surface),
                surface_size: std::cell::Cell::new((0, 0)),
                mapped_size: None,
                overlay_rgba: Vec::new(),
                overlay_size: (0, 0),
            })),
            window,
        })
    }

    /// Draws into the activity's window, through EGL and OpenGL ES.
    #[cfg(target_os = "android")]
    pub fn on_android(
        window: ndk::native_window::NativeWindow,
        size: (u32, u32),
    ) -> Result<Self, Box<dyn Error>> {
        use glutin::display::{Display, DisplayApiPreference};
        use winit::raw_window_handle::{AndroidDisplayHandle, RawDisplayHandle};
        let handle = window.window_handle()?.as_raw();
        // SAFETY: Android has one display, and EGL is the system's.
        let display = unsafe {
            Display::new(
                RawDisplayHandle::Android(AndroidDisplayHandle::new()),
                DisplayApiPreference::Egl,
            )?
        };
        let template = ConfigTemplateBuilder::new().compatible_with_native_window(handle).build();
        // SAFETY: the template's window is alive: it is `window`.
        let config = unsafe { display.find_configs(template)? }
            .next()
            .ok_or("EGL has no configuration for the window")?;
        let inner = PhysicalSize::new(window.width() as u32, window.height() as u32);
        Self::in_window(&config, handle, inner, size, window)
    }

    /// Makes the context and the surface in `window`, which `handle` is the handle of.
    fn in_window(
        config: &Config,
        handle: RawWindowHandle,
        inner: PhysicalSize<u32>,
        size: (u32, u32),
        window: HostWindow,
    ) -> Result<Self, Box<dyn Error>> {
        let display = config.display();
        let desktop = ContextAttributesBuilder::new().build(Some(handle));
        let embedded = |version| {
            ContextAttributesBuilder::new()
                .with_context_api(ContextApi::Gles(version))
                .build(Some(handle))
        };
        let attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            handle,
            at_least_one(inner.width),
            at_least_one(inner.height),
        );
        // SAFETY: the handle is this window's, which is dropped after the surface and the
        // context: fields are dropped in the order they are declared.
        let (context, surface) = unsafe {
            // OpenGL, or else OpenGL ES: 3.2 has texture buffers, for shared pictures.
            let context = display
                .create_context(config, &desktop)
                .or_else(|_| display.create_context(config, &embedded(Some(Version::new(3, 2)))))
                .or_else(|_| display.create_context(config, &embedded(None)))?;
            (context, display.create_window_surface(config, &attributes)?)
        };
        let context = context.make_current(&surface)?;
        // SAFETY: the context is current on this thread, and stays so. What is made here is only
        // used with it.
        unsafe {
            let gl =
                glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name));
            let renderer = gl.get_parameter_string(glow::RENDERER);
            let version = gl.get_parameter_string(glow::VERSION);
            log::info!(target: "video", "{renderer}, OpenGL {version}");
            #[cfg(unix)]
            let interop = interop::Interop::load(&gl, |name| display.get_proc_address(name));
            #[cfg(unix)]
            match &interop {
                Some(_) => log::info!(target: "video", "buffers of a GPU core can be shared"),
                None => log::info!(target: "video", "OpenGL cannot share buffers here"),
            }
            #[cfg(unix)]
            let from_buffer: Option<PictureProgram> = if interop.is_some() {
                match picture_program(&gl, FROM_BUFFER) {
                    Ok(program) => Some(program),
                    Err(e) => {
                        log::warn!(target: "video", "no program for shared buffers: {e}");
                        None
                    }
                }
            } else {
                None
            };
            #[cfg(unix)]
            let interop = interop.filter(|_| from_buffer.is_some());
            let pixels = texture(&gl)?;
            allocate(&gl, size.0 as i32, size.1 as i32, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            // Straight alpha. The window's own alpha stays as it is, or the desktop would be
            // seen through the menu where windows can be transparent.
            gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ZERO,
                glow::ONE,
            );
            let software_gl = env_forces_software_ui() || is_software_renderer(&renderer);
            let ui_gl = if software_gl {
                log::info!(
                    target: "video",
                    "software renderer detected ({renderer}); UI will use CPU painter fallback"
                );
                None
            } else {
                match UiGl::new(&gl, preamble(&gl, false)) {
                    Ok(ui) => {
                        log::info!(target: "video", "GPU-accelerated 2D UI enabled ({renderer})");
                        Some(ui)
                    }
                    Err(e) => {
                        log::warn!(target: "video", "GPU 2D UI shader failed ({e}); using CPU fallback");
                        None
                    }
                }
            };
            let gpu_accelerated = ui_gl.is_some();
            let gpu_epoch = NEXT_GPU_EPOCH.fetch_add(1, Ordering::Relaxed);
            Ok(Self {
                size,
                source: Source::Pixels,
                spare: Vec::new(),
                overlay_is_on: false,
                overlay_whole: false,
                overlay_top: false,
                shape: None,
                integer: false,
                picture_bounds: None,
                backend: Backend::Gl(Box::new(GlState {
                    pixels,
                    pixels_size: size,
                    upload: gl.create_buffer()?,
                    mapped: None,
                    overlay: texture(&gl)?,
                    overlay_tex_size: (0, 0),
                    overlay_upload: gl.create_buffer()?,
                    overlay_program: program(&gl, OVERLAY)?,
                    from_texture: picture_program(&gl, FROM_TEXTURE)?,
                    #[cfg(unix)]
                    from_buffer,
                    #[cfg(unix)]
                    interop,
                    #[cfg(unix)]
                    imported: Vec::new(),
                    #[cfg(unix)]
                    holding: None,
                    #[cfg(any(target_os = "android", target_os = "linux"))]
                    hardware: None,
                    vertices: gl.create_vertex_array()?,
                    ui_layer: None,
                    ui_over: None,
                    layer_program: program(&gl, LAYER)?,
                    ui_gl,
                    gpu_accelerated,
                    gpu_epoch,
                    gl,
                    surface,
                    context,
                })),
                window,
            })
        }
    }

    /// **Draws a view's display list into a part of the window on the GPU**, where it shows over
    /// every picture of the game from now on, above the image over the picture; `None` takes it
    /// away. It is drawn here, once, when the list changed: the game's pictures only show it.
    /// `place` is `x`, `y` from the top left, width and height, in the window's pixels, and the
    /// frame's size is the place's. Returns `false` where the GPU does not draw the interface.
    pub fn set_ui_layer(&mut self, frame: Option<&UiFrame>, place: [i32; 4]) -> bool {
        let Backend::Gl(gl_state) = &mut self.backend else { return false };
        let gl = &gl_state.gl;
        let Some(frame) = frame else {
            if let Some(layer) = gl_state.ui_layer.take() {
                // SAFETY: the context is current, and the layer's objects were made with it.
                unsafe {
                    gl.delete_framebuffer(layer.framebuffer);
                    gl.delete_texture(layer.texture);
                }
            }
            return true;
        };
        if !gl_state.gpu_accelerated || gl_state.ui_gl.is_none() {
            return false;
        }
        let size = frame.size;
        if size.0 == 0 || size.1 == 0 {
            return false;
        }
        // SAFETY: the context is current, and everything used was made with it.
        unsafe {
            if gl_state.ui_layer.as_ref().is_some_and(|l| l.size != size)
                && let Some(layer) = gl_state.ui_layer.take()
            {
                gl.delete_framebuffer(layer.framebuffer);
                gl.delete_texture(layer.texture);
            }
            if gl_state.ui_layer.is_none() {
                let Ok(texture) = gl.create_texture() else { return false };
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    size.0 as i32,
                    size.1 as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                for filter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, filter, glow::NEAREST as i32);
                }
                let Ok(framebuffer) = gl.create_framebuffer() else {
                    gl.delete_texture(texture);
                    return false;
                };
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                    gl.delete_framebuffer(framebuffer);
                    gl.delete_texture(texture);
                    return false;
                }
                gl_state.ui_layer = Some(UiLayer { framebuffer, texture, size, place });
            }
            let Some(layer) = gl_state.ui_layer.as_mut() else { return false };
            layer.place = place;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(layer.framebuffer));
            if let Some(ui) = &mut gl_state.ui_gl {
                ui.draw(gl, frame, size, true);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        true
    }

    /// **Keeps a view's display list, which every picture of the game has over it** from now on, in
    /// the part of the window at `place` (`x`, `y` from the top left, width and height), whose size
    /// is the frame's; `None` takes it away. Its instances and textures are uploaded here, once.
    /// Returns `false` where the GPU does not draw the interface.
    pub fn set_ui_over(&mut self, frame: Option<&UiFrame>, place: [i32; 4]) -> bool {
        let Backend::Gl(gl_state) = &mut self.backend else { return false };
        gl_state.ui_over = None;
        let Some(frame) = frame else { return true };
        let Some(ui) = gl_state.ui_gl.as_mut().filter(|_| gl_state.gpu_accelerated) else {
            return false;
        };
        // SAFETY: the context is current.
        unsafe { ui.keep(&gl_state.gl, frame) };
        gl_state.ui_over = Some(place);
        true
    }

    /// Uploads a frame's textures and draws nothing: what [`Video::set_ui_over`] keeps shows them
    /// from the next picture on. Returns `false` where the GPU does not draw the interface.
    pub fn update_ui_textures(&mut self, frame: &UiFrame) -> bool {
        let Backend::Gl(gl_state) = &mut self.backend else { return false };
        let Some(ui) = gl_state.ui_gl.as_mut().filter(|_| gl_state.gpu_accelerated) else {
            return false;
        };
        // SAFETY: the context is current.
        unsafe { ui.take_textures(&gl_state.gl, frame) };
        true
    }

    /// Returns `true` when hardware GPU acceleration is active for 2D UI rendering.
    #[must_use]
    pub fn is_gpu_accelerated(&self) -> bool {
        match &self.backend {
            Backend::Gl(gl) => gl.gpu_accelerated,
            #[cfg(not(target_os = "android"))]
            Backend::Soft(_) => false,
        }
    }

    /// Monotonic GPU context epoch for texture upload invalidation.
    #[must_use]
    pub fn gpu_epoch(&self) -> u64 {
        match &self.backend {
            Backend::Gl(gl) => gl.gpu_epoch,
            #[cfg(not(target_os = "android"))]
            Backend::Soft(_) => 0,
        }
    }

    /// Renders and presents a GPU 2D UI display list directly on the hardware GPU.
    /// Returns `false` when the active backend is software-only so the caller uses CPU fallback.
    pub fn draw_ui(&mut self, frame: &UiFrame) -> bool {
        let win = self.window_size();
        let Backend::Gl(gl) = &mut self.backend else {
            return false;
        };
        if !gl.gpu_accelerated {
            return false;
        }
        let Some(ui_gl) = &mut gl.ui_gl else {
            return false;
        };
        if win.width == 0 || win.height == 0 {
            return true;
        }
        // SAFETY: the GL context is current on this thread.
        unsafe {
            gl.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            ui_gl.draw(&gl.gl, frame, (win.width, win.height), true);
        }
        #[cfg(not(target_os = "android"))]
        self.window.pre_present_notify();
        if let Err(e) = gl.surface.swap_buffers(&gl.context) {
            log::error!(target: "video", "cannot present GPU UI frame: {e}");
        }
        true
    }

    /// Renders the paused game picture and composites a GPU 2D UI display list directly on top
    /// with zero full-window CPU rasterization or RGBA texture upload.
    pub fn draw_ui_over(&mut self, frame: &UiFrame) -> bool {
        let win = self.window_size();
        if win.width == 0 || win.height == 0 {
            return true;
        }
        let place = self.picture_place(win.width, win.height);
        let size = self.size;
        let source = self.source;
        let Backend::Gl(gl_state) = &mut self.backend else {
            return false;
        };
        if !gl_state.gpu_accelerated {
            return false;
        }
        if gl_state.ui_gl.is_none() {
            return false;
        }
        let gl = &gl_state.gl;
        // SAFETY: the GL context is current and all objects belong to it.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            let (width, height) = size;
            let [x, y, w, h] = place;
            if width > 0 && height > 0 && w > 0 && h > 0 {
                let program = match source {
                    Source::Pixels => {
                        gl.bind_texture(glow::TEXTURE_2D, Some(gl_state.pixels));
                        gl.use_program(Some(gl_state.from_texture.program));
                        Some(&gl_state.from_texture)
                    }
                    #[cfg(unix)]
                    Source::Shared { at, first, stride } => {
                        if let Some(program) = &gl_state.from_buffer {
                            gl.bind_texture(
                                glow::TEXTURE_BUFFER,
                                Some(gl_state.imported[at].texture),
                            );
                            gl.use_program(Some(program.program));
                            gl.uniform_1_i32(program.first.as_ref(), first);
                            gl.uniform_1_i32(program.stride.as_ref(), stride);
                            Some(program)
                        } else {
                            None
                        }
                    }
                    #[cfg(any(target_os = "android", target_os = "linux"))]
                    Source::Hardware => gl_state.hardware.as_ref().and_then(|h| h.bind(gl)),
                };
                if let Some(program) = program {
                    gl.viewport(x, y, w, h);
                    gl.uniform_2_i32(program.size.as_ref(), width as i32, height as i32);
                    gl.uniform_4_f32(
                        program.place.as_ref(),
                        x as f32,
                        y as f32,
                        w as f32,
                        h as f32,
                    );
                    gl.bind_vertex_array(Some(gl_state.vertices));
                    gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                }
            }
            if let Some(ui_gl) = &mut gl_state.ui_gl {
                ui_gl.draw(&gl_state.gl, frame, (win.width, win.height), false);
            }
        }
        #[cfg(not(target_os = "android"))]
        self.window.pre_present_notify();
        if let Err(e) = gl_state.surface.swap_buffers(&gl_state.context) {
            log::error!(target: "video", "cannot present GPU UI overlay: {e}");
        }
        true
    }

    /// Follows the window's new size.
    pub fn resize(&self, width: u32, height: u32) {
        match &self.backend {
            Backend::Gl(gl) => {
                gl.surface.resize(&gl.context, at_least_one(width), at_least_one(height));
            }
            #[cfg(not(target_os = "android"))]
            Backend::Soft(soft) => {
                let _ = soft.surface.borrow_mut().resize(at_least_one(width), at_least_one(height));
            }
        }
    }

    /// Whether the window fills its screen.
    pub fn is_fullscreen(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        return self.window.fullscreen().is_some();
        // An activity has all of the screen.
        #[cfg(target_os = "android")]
        true
    }

    /// Makes the window fill its screen, or not. The pointer stays, for a double click.
    pub fn set_fullscreen(&self, full: bool) {
        #[cfg(not(target_os = "android"))]
        self.window.set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
        #[cfg(target_os = "android")]
        let _ = full;
    }

    /// Sets the window's title. An activity has none.
    pub fn set_title(&self, title: &str) {
        #[cfg(not(target_os = "android"))]
        self.window.set_title(title);
        #[cfg(target_os = "android")]
        let _ = title;
    }

    /// Minimizes the desktop window.
    #[cfg(not(target_os = "android"))]
    pub fn minimize(&self) {
        self.window.set_minimized(true);
    }

    /// Whether the desktop window is currently maximized.
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn is_maximized(&self) -> bool {
        self.window.is_maximized()
    }

    /// Toggles maximized state on the desktop window and returns the new state.
    #[cfg(not(target_os = "android"))]
    pub fn toggle_maximize(&self) -> bool {
        let next = !self.window.is_maximized();
        self.window.set_maximized(next);
        next
    }

    /// Begins an interactive compositor/window-manager move drag (client-side decorations).
    #[cfg(not(target_os = "android"))]
    pub fn drag_window(&self) {
        let _ = self.window.drag_window();
    }

    /// Begins an interactive compositor/window-manager edge resize drag (client-side decorations).
    #[cfg(not(target_os = "android"))]
    pub fn drag_resize_window(&self, direction: winit::window::ResizeDirection) {
        let _ = self.window.drag_resize_window(direction);
    }

    /// Updates the desktop window cursor icon.
    #[cfg(not(target_os = "android"))]
    pub fn set_cursor_icon(&self, icon: winit::window::CursorIcon) {
        self.window.set_cursor(icon);
    }

    /// OS dark/light theme preference reported by the windowing system, when available.
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn is_dark_mode(&self) -> Option<bool> {
        self.window.theme().map(|t| t == winit::window::Theme::Dark)
    }

    /// Host display metrics (DPI scale, touch availability, safe-area insets, and dark mode).
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn display_metrics(&self) -> crate::shell::DisplayMetrics {
        crate::shell::DisplayMetrics {
            dark_mode: self.is_dark_mode(),
            ..crate::shell::DisplayMetrics::default()
        }
    }

    /// The window's pixels for one of its points.
    #[must_use]
    pub fn scale_factor(&self) -> f64 {
        #[cfg(not(target_os = "android"))]
        return self.window.scale_factor();
        #[cfg(target_os = "android")]
        1.0
    }

    /// The window's size in pixels, which a picture of its own size fills dot for dot.
    pub fn window_pixels(&self) -> (u32, u32) {
        let size = self.window_size();
        (size.width, size.height)
    }

    /// The window's size in pixels.
    fn window_size(&self) -> PhysicalSize<u32> {
        #[cfg(not(target_os = "android"))]
        return self.window.inner_size();
        #[cfg(target_os = "android")]
        PhysicalSize::new(self.window.width() as u32, self.window.height() as u32)
    }

    /// Sets whether showing a picture waits for the screen. Without it, the game alone keeps the
    /// time.
    pub fn set_vsync(&self, on: bool) {
        let Backend::Gl(gl) = &self.backend else { return };
        let interval =
            if on { SwapInterval::Wait(NonZeroU32::MIN) } else { SwapInterval::DontWait };
        if let Err(e) = gl.surface.set_swap_interval(&gl.context, interval) {
            log::warn!(target: "video", "cannot turn VSync {}: {e}", if on { "on" } else { "off" });
        }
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
    /// or `None` to fit the full window. Used by mobile Bezel touch mode.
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
        assert_eq!(rgba.len(), width as usize * height as usize * 4);
        if width == 0 || height == 0 {
            self.overlay_is_on = false;
            return;
        }
        let Backend::Gl(gl_state) = &mut self.backend else {
            #[cfg(not(target_os = "android"))]
            if let Backend::Soft(soft) = &mut self.backend {
                soft.overlay_size = (width, height);
                soft.overlay_rgba.clear();
                soft.overlay_rgba.extend_from_slice(rgba);
            }
            return;
        };
        let len = rgba.len();
        // SAFETY: the context is current, the texture and PBO were made with it, and `rgba` has
        // exact tightly packed RGBA8 bytes for `width * height`.
        unsafe {
            let gl = &gl_state.gl;
            gl.bind_texture(glow::TEXTURE_2D, Some(gl_state.overlay));
            if gl_state.overlay_tex_size != (width, height) {
                allocate(gl, width as i32, height as i32, None);
                gl_state.overlay_tex_size = (width, height);
            }
            // Stream full-screen overlays through an orphaned PBO (matching `set_pixels`) so
            // `glTexSubImage2D` never stalls waiting for the GPU's previous frame read.
            let mut uploaded_pbo = false;
            if let Ok(len_i32) = i32::try_from(len)
                && len_i32 > 0
            {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(gl_state.overlay_upload));
                gl.buffer_data_size(glow::PIXEL_UNPACK_BUFFER, len_i32, glow::STREAM_DRAW);
                let access = glow::MAP_WRITE_BIT | glow::MAP_INVALIDATE_BUFFER_BIT;
                let ptr = gl.map_buffer_range(glow::PIXEL_UNPACK_BUFFER, 0, len_i32, access);
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(rgba.as_ptr(), ptr, len);
                    gl.unmap_buffer(glow::PIXEL_UNPACK_BUFFER);
                    gl.tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        0,
                        0,
                        width as i32,
                        height as i32,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::BufferOffset(0),
                    );
                    uploaded_pbo = true;
                }
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            }
            if !uploaded_pbo {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(rgba)),
                );
            }
        }
    }

    /// Updates a rectangular sub-region `(x, y, width, height)` of the currently active overlay
    /// texture without reallocating or re-uploading the full screen.
    pub fn update_overlay_region(&mut self, x: i32, y: i32, width: u32, height: u32, rgba: &[u8]) {
        if !self.overlay_is_on || width == 0 || height == 0 || x < 0 || y < 0 {
            return;
        }
        assert_eq!(rgba.len(), width as usize * height as usize * 4);
        match &mut self.backend {
            Backend::Gl(gl_state) => {
                if (x as u32).saturating_add(width) > gl_state.overlay_tex_size.0
                    || (y as u32).saturating_add(height) > gl_state.overlay_tex_size.1
                {
                    return;
                }
                // SAFETY: the context is current, the texture has been allocated to `overlay_tex_size`,
                // the sub-rectangle fits within it, and `rgba` has exact tightly packed RGBA8 bytes.
                unsafe {
                    gl_state.gl.bind_texture(glow::TEXTURE_2D, Some(gl_state.overlay));
                    gl_state.gl.tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        x,
                        y,
                        width as i32,
                        height as i32,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(rgba)),
                    );
                }
            }
            #[cfg(not(target_os = "android"))]
            Backend::Soft(soft) => {
                if (x as u32).saturating_add(width) > soft.overlay_size.0
                    || (y as u32).saturating_add(height) > soft.overlay_size.1
                {
                    return;
                }
                let dst_stride = soft.overlay_size.0 as usize * 4;
                let src_stride = width as usize * 4;
                for row in 0..height as usize {
                    let dst_off = (y as usize + row) * dst_stride + x as usize * 4;
                    let src_off = row * src_stride;
                    soft.overlay_rgba[dst_off..dst_off + src_stride]
                        .copy_from_slice(&rgba[src_off..src_off + src_stride]);
                }
            }
        }
    }

    /// Memory for the next picture's pixels, of this size: the driver's, from which the GPU
    /// copies them, so nothing else copies them. [`Video::upload_pixels`] shows them.
    pub(crate) fn map_pixels(&mut self, size: (u32, u32)) -> &mut [u8] {
        #[cfg(unix)]
        self.release();
        let length = bytes(size);
        let Backend::Gl(gl_state) = &mut self.backend else {
            #[cfg(not(target_os = "android"))]
            if let Backend::Soft(soft) = &mut self.backend {
                soft.mapped_size = Some(size);
            }
            self.spare.resize(length, 0);
            return &mut self.spare;
        };
        // SAFETY: the context is current, and the buffer was made with it. A mapping that was
        // there is ended first. What the driver maps has `length` bytes, and it stays mapped
        // until `upload_pixels` or the next call: both need `&mut self`, so the slice that is
        // given here is gone by then. Nothing else uses the buffer while it is mapped.
        unsafe {
            let gl = &gl_state.gl;
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(gl_state.upload));
            if let Some(Mapped::Driver(_)) = gl_state.mapped.take() {
                gl.unmap_buffer(glow::PIXEL_UNPACK_BUFFER);
            }
            let mut at = std::ptr::null_mut();
            if length > 0
                && let Ok(length) = i32::try_from(length)
            {
                // A new store, so the GPU can still copy from the last one.
                gl.buffer_data_size(glow::PIXEL_UNPACK_BUFFER, length, glow::STREAM_DRAW);
                let access = glow::MAP_WRITE_BIT | glow::MAP_INVALIDATE_BUFFER_BIT;
                at = gl.map_buffer_range(glow::PIXEL_UNPACK_BUFFER, 0, length, access);
            }
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            if at.is_null() {
                if length > 0 {
                    log::warn!(target: "video", "the driver gave no memory for the picture");
                }
                gl_state.mapped = Some(Mapped::Memory(size));
                self.spare.resize(length, 0);
                return &mut self.spare;
            }
            gl_state.mapped = Some(Mapped::Driver(size));
            std::slice::from_raw_parts_mut(at, length)
        }
    }

    /// Shows the pixels that were written since [`Video::map_pixels`], from the next drawing on.
    pub(crate) fn upload_pixels(&mut self) {
        let Backend::Gl(gl_state) = &mut self.backend else {
            #[cfg(not(target_os = "android"))]
            if let Backend::Soft(soft) = &mut self.backend
                && let Some(size) = soft.mapped_size.take()
            {
                self.size = size;
                self.source = Source::Pixels;
            }
            return;
        };
        let Some(mapped) = gl_state.mapped.take() else { return };
        let (Mapped::Driver(size) | Mapped::Memory(size)) = mapped;
        let (w, h) = (size.0 as i32, size.1 as i32);
        // SAFETY: the context is current, and everything was made with it. A mapped buffer is
        // unmapped before the GPU reads it, and has the picture's bytes, as `spare` does.
        unsafe {
            let gl = &gl_state.gl;
            gl.bind_texture(glow::TEXTURE_2D, Some(gl_state.pixels));
            if gl_state.pixels_size != size {
                allocate(gl, w, h, None);
                gl_state.pixels_size = size;
            }
            match mapped {
                Mapped::Driver(_) => {
                    gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(gl_state.upload));
                    gl.unmap_buffer(glow::PIXEL_UNPACK_BUFFER);
                    let from = glow::PixelUnpackData::BufferOffset(0);
                    gl.tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        0,
                        0,
                        w,
                        h,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        from,
                    );
                    gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                }
                Mapped::Memory(_) if w > 0 && h > 0 => {
                    let from = glow::PixelUnpackData::Slice(Some(&self.spare[..bytes(size)]));
                    gl.tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        0,
                        0,
                        w,
                        h,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        from,
                    );
                }
                Mapped::Memory(_) => {}
            }
        }
        self.size = size;
        self.source = Source::Pixels;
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

    /// Which GPU OpenGL draws with, if it can share buffers with a core.
    pub(crate) fn sharing(&self) -> Option<Sharing> {
        #[cfg(unix)]
        if let Backend::Gl(gl_state) = &self.backend {
            return gl_state.interop.as_ref().map(|interop| interop.sharing.clone());
        }
        None
    }

    /// Drops the shared buffers (without releasing them) after the GPU is done with them, and
    /// imports these.
    #[cfg(unix)]
    pub(crate) fn import(&mut self, buffers: Vec<SharedBuffer>) -> Result<(), String> {
        let Backend::Gl(gl_state) = &mut self.backend else {
            return Err("OpenGL cannot share buffers in software mode".into());
        };
        let Some(interop) = &gl_state.interop else {
            return Err("OpenGL cannot share buffers here".into());
        };
        // SAFETY: the context is current, and what is deleted was made with it. `finish` waits
        // until no command uses the old buffers.
        unsafe {
            gl_state.gl.finish();
            for imported in gl_state.imported.drain(..) {
                interop.delete(&gl_state.gl, imported);
            }
        }
        gl_state.holding = None;
        if let Source::Shared { .. } = self.source {
            self.source = Source::Pixels;
            self.size = gl_state.pixels_size;
        }
        for buffer in buffers {
            // SAFETY: as above. Each fd is given to OpenGL, which owns it from then on.
            match unsafe { interop.import(&gl_state.gl, buffer) } {
                Ok(imported) => gl_state.imported.push(imported),
                Err(why) => {
                    // SAFETY: as above.
                    unsafe {
                        for imported in gl_state.imported.drain(..) {
                            interop.delete(&gl_state.gl, imported);
                        }
                    }
                    return Err(why);
                }
            }
        }
        Ok(())
    }

    /// Shows a picture in a shared buffer from the next drawing on. Before the first drawing
    /// of it, OpenGL waits for the core's GPU to be done with it, without waiting here.
    pub(crate) fn show_shared(&mut self, picture: SharedPicture) -> Result<(), String> {
        #[cfg(not(unix))]
        return Err(format!("buffer {} was never shared", picture.id));
        #[cfg(unix)]
        {
            let Backend::Gl(gl_state) = &mut self.backend else {
                return Err("OpenGL cannot share buffers in software mode".into());
            };
            if gl_state.interop.is_none() {
                return Err("OpenGL cannot share buffers here".into());
            }
            let Some(at) = gl_state.imported.iter().position(|b| b.id == picture.id) else {
                return Err(format!("buffer {} was never shared", picture.id));
            };
            let SharedPicture { size: (w, h), offset, stride, .. } = picture;
            let rows = u64::from(h.saturating_sub(1)) * u64::from(stride);
            let end = offset + rows + u64::from(w) * 4;
            let texels = |n: u64| i32::try_from(n / 4).ok();
            let (Some(first), Some(stride)) = (texels(offset), texels(stride.into())) else {
                return Err("the picture is too far into its buffer".into());
            };
            if !offset.is_multiple_of(4)
                || !picture.stride.is_multiple_of(4)
                || u64::from(picture.stride) < u64::from(w) * 4
                || (h > 0 && end > gl_state.imported[at].size)
            {
                return Err(format!("the picture does not fit in buffer {}", picture.id));
            }
            if gl_state.holding != Some(at) {
                if let (Some(old), Some(interop)) = (gl_state.holding.take(), &gl_state.interop) {
                    // SAFETY: the context is current, and the semaphore and buffer were made with it.
                    unsafe {
                        interop.signal(&gl_state.imported[old]);
                        gl_state.gl.flush();
                    }
                }
                if let Some(interop) = &gl_state.interop {
                    // SAFETY: the context is current, and the semaphore and buffer were made
                    // with it.
                    unsafe { interop.wait(&gl_state.imported[at]) };
                }
                gl_state.holding = Some(at);
            }
            self.source = Source::Shared { at, first, stride };
            self.size = (w, h);
            Ok(())
        }
    }

    /// Shows a picture that a decoder left in the GPU's memory from the next drawing on. OpenGL
    /// waits for whoever made it, without waiting here.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    pub(crate) fn show_hardware(
        &mut self,
        picture: crate::screen::HardwarePicture,
    ) -> Result<(), String> {
        self.release();
        #[cfg(target_os = "android")]
        let Backend::Gl(gl_state) = &mut self.backend;
        #[cfg(target_os = "linux")]
        let Backend::Gl(gl_state) = &mut self.backend else {
            return Err("there is no OpenGL".into());
        };
        let GlState { gl, hardware, context, .. } = &mut **gl_state;
        let size = picture.size;
        // SAFETY: the context is current, and so is its loader. The picture's buffer is what
        // `HardwarePicture` says.
        unsafe {
            if hardware.is_none() {
                let display = context.display();
                #[cfg(target_os = "linux")]
                if !matches!(display, glutin::display::Display::Egl(_)) {
                    return Err("the window's OpenGL is not EGL's".into());
                }
                *hardware =
                    Some(hardware::Hardware::load(gl, |name| display.get_proc_address(name))?);
            }
            if let Some(hardware) = hardware {
                hardware.show(gl, picture)?;
            }
        }
        self.source = Source::Hardware;
        self.size = size;
        Ok(())
    }

    /// Gives the shared buffer that is shown back to the core.
    #[cfg(unix)]
    fn release(&mut self) {
        let Backend::Gl(gl_state) = &mut self.backend else { return };
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if let Some(hardware) = &mut gl_state.hardware {
            // SAFETY: the context is current.
            unsafe { hardware.give_back(&gl_state.gl) };
        }
        let (Some(at), Some(interop)) = (gl_state.holding.take(), &gl_state.interop) else {
            return;
        };
        // SAFETY: the context is current, and the semaphore and buffer were made with it.
        unsafe {
            interop.signal(&gl_state.imported[at]);
            gl_state.gl.flush();
        }
    }

    /// Releases every shared GPU buffer and hardware picture imported from an ended session.
    pub(crate) fn clear_shared(&mut self) {
        let Backend::Gl(gl_state) = &mut self.backend else { return };
        #[cfg(unix)]
        {
            if let (Some(at), Some(interop)) = (gl_state.holding.take(), &gl_state.interop) {
                // SAFETY: the context is current, and the semaphore and buffer were made with it.
                unsafe {
                    interop.signal(&gl_state.imported[at]);
                    gl_state.gl.flush();
                }
            }
            if !gl_state.imported.is_empty()
                && let Some(interop) = &gl_state.interop
            {
                // SAFETY: the context is current, and `finish` waits until no command uses the
                // imported buffers or semaphores before deleting them.
                unsafe {
                    gl_state.gl.finish();
                    for imported in gl_state.imported.drain(..) {
                        interop.delete(&gl_state.gl, imported);
                    }
                }
            }
            if let Source::Shared { .. } = self.source {
                self.source = Source::Pixels;
                self.size = gl_state.pixels_size;
            }
        }
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            if let Some(hardware) = &mut gl_state.hardware {
                // SAFETY: the context is current.
                unsafe { hardware.clear(&gl_state.gl) };
            }
            if let Source::Hardware = self.source {
                self.source = Source::Pixels;
                self.size = gl_state.pixels_size;
            }
        }
        #[cfg(not(unix))]
        let _ = gl_state;
    }

    /// Shows the picture again, with what is over it.
    pub fn show(&self) {
        match &self.backend {
            Backend::Gl(gl_state) => {
                if !self.draw_gl(gl_state) {
                    return;
                }
                #[cfg(not(target_os = "android"))]
                self.window.pre_present_notify();
                if let Err(e) = gl_state.surface.swap_buffers(&gl_state.context) {
                    log::error!(target: "video", "cannot show the picture: {e}");
                }
            }
            #[cfg(not(target_os = "android"))]
            Backend::Soft(soft) => {
                self.show_soft(soft);
            }
        }
    }

    /// Blits the CPU picture (and optional alpha overlay) into the `softbuffer` window.
    #[cfg(not(target_os = "android"))]
    fn show_soft(&self, soft: &SoftState) {
        let win = self.window_size();
        if win.width == 0 || win.height == 0 {
            return;
        }
        let mut surface = soft.surface.borrow_mut();
        let target_size = (win.width, win.height);
        if soft.surface_size.get() != target_size {
            if surface.resize(at_least_one(win.width), at_least_one(win.height)).is_err() {
                return;
            }
            soft.surface_size.set(target_size);
        }
        let Ok(mut buf) = surface.buffer_mut() else {
            return;
        };
        let (ww, wh) = (win.width as usize, win.height as usize);
        let (sw, sh) = (self.size.0 as usize, self.size.1 as usize);
        if sw == ww && sh == wh && self.spare.len() >= ww * wh * 4 {
            // Fast 1:1 full-window blit (typical for frontend UI in software fallback mode).
            for (dst, src) in buf.iter_mut().zip(self.spare.as_chunks::<4>().0) {
                *dst = (u32::from(src[0]) << 16) | (u32::from(src[1]) << 8) | u32::from(src[2]);
            }
        } else {
            buf.fill(0);
            if sw > 0 && sh > 0 && self.spare.len() >= sw * sh * 4 {
                let [px, py_gl, pw, ph] = self.picture_place(win.width, win.height);
                let py = win.height as i32 - (py_gl + ph);
                let px0 = px.max(0) as usize;
                let py0 = py.max(0) as usize;
                let x1 = (px + pw).min(win.width as i32).max(0) as usize;
                let y1 = (py + ph).min(win.height as i32).max(0) as usize;
                let pw_u = pw.max(1) as usize;
                let ph_u = ph.max(1) as usize;
                // 16.16 fixed-point horizontal stepping eliminates per-pixel integer division.
                let x_step = (((sw as u64) << 16) / pw_u as u64) as usize;
                let max_sx = sw - 1;
                for y in py0..y1 {
                    let sy = ((y - py0) * sh / ph_u).min(sh - 1);
                    let src_row = &self.spare[sy * sw * 4..];
                    let dst_row = &mut buf[y * ww..];
                    let mut sx_fp = 0usize;
                    for pixel in dst_row.iter_mut().take(x1).skip(px0) {
                        let sx = (sx_fp >> 16).min(max_sx) * 4;
                        sx_fp += x_step;
                        *pixel = (u32::from(src_row[sx]) << 16)
                            | (u32::from(src_row[sx + 1]) << 8)
                            | u32::from(src_row[sx + 2]);
                    }
                }
            }
        }
        if self.overlay_is_on && !soft.overlay_rgba.is_empty() {
            let (ow, oh) = (soft.overlay_size.0 as usize, soft.overlay_size.1 as usize);
            if ow > 0 && oh > 0 && soft.overlay_rgba.len() >= ow * oh * 4 {
                let [ox, oy_gl, odw, odh] = self.overlay_place(win.width, win.height);
                let oy = win.height as i32 - (oy_gl + odh);
                let ox0 = ox.max(0) as usize;
                let oy0 = oy.max(0) as usize;
                let x1 = (ox + odw).min(win.width as i32).max(0) as usize;
                let y1 = (oy + odh).min(win.height as i32).max(0) as usize;
                let odw_u = odw.max(1) as usize;
                let odh_u = odh.max(1) as usize;
                let x_step = (((ow as u64) << 16) / odw_u as u64) as usize;
                let max_sx = ow - 1;
                #[inline(always)]
                fn div255(v: u32) -> u32 {
                    let t = v + 128;
                    (t + (t >> 8)) >> 8
                }
                for y in oy0..y1 {
                    let sy = ((y - oy0) * oh / odh_u).min(oh - 1);
                    let src_row = &soft.overlay_rgba[sy * ow * 4..];
                    let dst_row = &mut buf[y * ww..];
                    let mut sx_fp = 0usize;
                    for pixel in dst_row.iter_mut().take(x1).skip(ox0) {
                        let sx = (sx_fp >> 16).min(max_sx) * 4;
                        sx_fp += x_step;
                        let a = u32::from(src_row[sx + 3]);
                        if a == 0 {
                            continue;
                        }
                        if a == 255 {
                            *pixel = (u32::from(src_row[sx]) << 16)
                                | (u32::from(src_row[sx + 1]) << 8)
                                | u32::from(src_row[sx + 2]);
                        } else {
                            let inv = 255 - a;
                            let d = *pixel;
                            let dr = div255(((d >> 16) & 0xff) * inv + u32::from(src_row[sx]) * a);
                            let dg =
                                div255(((d >> 8) & 0xff) * inv + u32::from(src_row[sx + 1]) * a);
                            let db = div255((d & 0xff) * inv + u32::from(src_row[sx + 2]) * a);
                            *pixel = (dr << 16) | (dg << 8) | db;
                        }
                    }
                }
            }
        }
        self.window.pre_present_notify();
        let _ = buf.present();
    }

    /// The last picture as it is in the window, with what is over it: its size, and three bytes
    /// for each dot.
    pub fn capture(&self) -> Option<((u32, u32), Vec<u8>)> {
        let Backend::Gl(gl_state) = &self.backend else {
            let (w, h) = self.size;
            if w == 0 || h == 0 || self.spare.len() < bytes(self.size) {
                return None;
            }
            let rgb: Vec<u8> = self.spare[..bytes(self.size)]
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            return Some(((w, h), rgb));
        };
        if !self.draw_gl(gl_state) {
            return None;
        }
        let window = self.window_size();
        let [x, y, w, h] = if gl_state.ui_over.is_some() {
            [0, 0, window.width as i32, window.height as i32]
        } else if self.overlay_is_on {
            self.overlay_place(window.width, window.height)
        } else {
            self.picture_place(window.width, window.height)
        };
        let (width, height) = (w.unsigned_abs(), h.unsigned_abs());
        let line = width as usize * 3;
        let mut rgb = vec![0; line * height as usize];
        // SAFETY: the context is current, and there is room for all that OpenGL writes: three
        // bytes for each dot, without anything between the lines.
        unsafe {
            gl_state.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            gl_state.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            let pixels = glow::PixelPackData::Slice(Some(&mut rgb));
            gl_state.gl.read_pixels(x, y, w, h, glow::RGB, glow::UNSIGNED_BYTE, pixels);
        }
        // OpenGL starts with the bottom line.
        let rgb = rgb.chunks_exact(line.max(1)).rev().flatten().copied().collect();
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
        let Backend::Gl(gl_state) = &self.backend else {
            let len = bytes(self.size);
            if self.spare.len() < len {
                return None;
            }
            return Some((self.size, self.spare[..len].to_vec()));
        };
        let line = bytes((width, 1));
        let mut rgba = vec![0; bytes(self.size)];
        // SAFETY: the context is current, and what is made here is deleted here. At the size of
        // the picture, each pixel is one dot. There is room for all that OpenGL writes.
        unsafe {
            let gl = &gl_state.gl;
            let target = texture(gl).ok()?;
            allocate(gl, w, h, None);
            let Ok(buffer) = gl.create_framebuffer() else {
                gl.delete_texture(target);
                return None;
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(buffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(target),
                0,
            );
            let complete = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if complete == glow::FRAMEBUFFER_COMPLETE {
                self.draw_picture_gl(gl_state, [0, 0, w, h]);
                gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
                let pixels = glow::PixelPackData::Slice(Some(&mut rgba));
                gl.read_pixels(0, 0, w, h, glow::RGBA, glow::UNSIGNED_BYTE, pixels);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(buffer);
            gl.delete_texture(target);
            if complete != glow::FRAMEBUFFER_COMPLETE {
                return None;
            }
        }
        // OpenGL starts with the bottom line.
        let rgba = rgba.chunks_exact(line).rev().flatten().copied().collect();
        Some((self.size, rgba))
    }

    /// Draws all of the window, unless it has no size now.
    fn draw_gl(&self, gl_state: &GlState) -> bool {
        let window = self.window_size();
        if window.width == 0 || window.height == 0 {
            return false;
        }
        let gl = &gl_state.gl;
        // SAFETY: the context is current, and everything used was made with it.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            self.draw_picture_gl(gl_state, self.picture_place(window.width, window.height));
            // Without a list the image can have the view's bar itself, and the layer is over it.
            let over = gl_state.ui_over.zip(gl_state.ui_gl.as_ref());
            let top = over.is_some() && self.overlay_top;
            if !top {
                self.draw_overlay_gl(gl_state, (window.width, window.height));
            }
            if let Some((place, ui)) = over {
                ui.draw_kept(gl, place, window.height);
            }
            if let Some(layer) = &gl_state.ui_layer {
                let [x, y, w, h] = layer.place;
                gl.viewport(x, window.height as i32 - y - h, w, h);
                gl.use_program(Some(gl_state.layer_program));
                gl.bind_vertex_array(Some(gl_state.vertices));
                gl.bind_texture(glow::TEXTURE_2D, Some(layer.texture));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            if top {
                self.draw_overlay_gl(gl_state, (window.width, window.height));
            }
        }
        true
    }

    /// Draws the image over the picture, if there is one.
    ///
    /// # Safety
    /// The context has to be current.
    unsafe fn draw_overlay_gl(&self, gl_state: &GlState, (width, height): (u32, u32)) {
        if !self.overlay_is_on {
            return;
        }
        let gl = &gl_state.gl;
        let [x, y, w, h] = self.overlay_place(width, height);
        // SAFETY: the caller sees to it, and everything used was made with this context.
        unsafe {
            gl.viewport(x, y, w, h);
            gl.enable(glow::BLEND);
            gl.use_program(Some(gl_state.overlay_program));
            gl.bind_vertex_array(Some(gl_state.vertices));
            gl.bind_texture(glow::TEXTURE_2D, Some(gl_state.overlay));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.disable(glow::BLEND);
        }
    }

    /// Draws the picture into this place of the framebuffer that is bound.
    ///
    /// # Safety
    /// The context has to be current.
    unsafe fn draw_picture_gl(&self, gl_state: &GlState, place: Place) {
        let (width, height) = self.size;
        let [x, y, w, h] = place;
        if width == 0 || height == 0 || w <= 0 || h <= 0 {
            return;
        }
        let gl = &gl_state.gl;
        // SAFETY: the caller sees to it, and everything used was made with this context.
        unsafe {
            let program = match self.source {
                Source::Pixels => {
                    gl.bind_texture(glow::TEXTURE_2D, Some(gl_state.pixels));
                    gl.use_program(Some(gl_state.from_texture.program));
                    &gl_state.from_texture
                }
                #[cfg(unix)]
                Source::Shared { at, first, stride } => {
                    let Some(program) = &gl_state.from_buffer else { return };
                    gl.bind_texture(glow::TEXTURE_BUFFER, Some(gl_state.imported[at].texture));
                    gl.use_program(Some(program.program));
                    gl.uniform_1_i32(program.first.as_ref(), first);
                    gl.uniform_1_i32(program.stride.as_ref(), stride);
                    program
                }
                #[cfg(any(target_os = "android", target_os = "linux"))]
                Source::Hardware => {
                    let Some(program) = gl_state.hardware.as_ref().and_then(|h| h.bind(gl)) else {
                        return;
                    };
                    program
                }
            };
            gl.viewport(x, y, w, h);
            gl.uniform_2_i32(program.size.as_ref(), width as i32, height as i32);
            gl.uniform_4_f32(program.place.as_ref(), x as f32, y as f32, w as f32, h as f32);
            gl.bind_vertex_array(Some(gl_state.vertices));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// Whether OpenGL has had an error, for checks.
    pub fn error(&self) -> Option<u32> {
        let Backend::Gl(gl_state) = &self.backend else { return None };
        // SAFETY: the context is current.
        match unsafe { gl_state.gl.get_error() } {
            glow::NO_ERROR => None,
            e => Some(e),
        }
    }
}

/// Makes a texture that is smoothed, and leaves it bound.
///
/// # Safety
/// The context has to be current.
unsafe fn texture(gl: &glow::Context) -> Result<glow::Texture, String> {
    // SAFETY: the caller sees to it.
    unsafe {
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        Ok(texture)
    }
}

/// Gives the bound texture a new size, and an image if there is one.
///
/// # Safety
/// The context has to be current, and the image has to have four bytes for each dot.
unsafe fn allocate(gl: &glow::Context, width: i32, height: i32, rgba: Option<&[u8]>) {
    // SAFETY: the caller sees to it.
    unsafe {
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(rgba),
        );
    }
}

/// The first lines of a shader: the version of its language, and what an embedded one needs.
/// Texture buffers need version 3.20 there.
fn preamble(gl: &glow::Context, buffers: bool) -> &'static str {
    match (gl.version().is_embedded, buffers) {
        (true, false) => "#version 300 es\nprecision highp float;\nprecision highp int;\n",
        (true, true) => "#version 320 es\nprecision highp float;\nprecision highp int;\n",
        (false, _) => "#version 330 core\n",
    }
}

/// Makes a program from [`VERTEX`] and this fragment shader.
///
/// # Safety
/// The context has to be current.
unsafe fn program(gl: &glow::Context, fragment: &str) -> Result<glow::Program, String> {
    let preamble = preamble(gl, fragment.contains("samplerBuffer"));
    // An extension is named ahead of everything but the version.
    let (extension, fragment) = match fragment.find('\n') {
        Some(end) if fragment.starts_with("#extension") => fragment.split_at(end + 1),
        _ => ("", fragment),
    };
    let (version, precision) = preamble.split_at(preamble.find('\n').map_or(0, |end| end + 1));
    // SAFETY: the caller sees to it.
    unsafe {
        let program = gl.create_program()?;
        for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, fragment)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{version}{extension}{precision}{source}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader));
            }
            gl.attach_shader(program, shader);
            // It goes when the program does.
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program));
        }
        Ok(program)
    }
}

/// Makes the program that draws the picture with dots from `fetch`.
///
/// # Safety
/// The context has to be current.
unsafe fn picture_program(gl: &glow::Context, fetch: &str) -> Result<PictureProgram, String> {
    // SAFETY: the caller sees to it.
    unsafe {
        let program = program(gl, &format!("{fetch}{PICTURE}"))?;
        let at = |name| gl.get_uniform_location(program, name);
        Ok(PictureProgram {
            size: at("size"),
            place: at("place"),
            #[cfg(unix)]
            first: at("first"),
            #[cfg(unix)]
            stride: at("stride"),
            program,
        })
    }
}

fn at_least_one(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN)
}

/// OpenGL's side of buffers that a core on the GPU shares: `GL_EXT_memory_object_fd` and
/// `GL_EXT_semaphore_fd`, which glow does not have.
#[cfg(unix)]
mod interop {
    use std::ffi::{CStr, c_void};
    use std::os::fd::IntoRawFd;

    use glow::HasContext;

    use crate::screen::{SharedBuffer, Sharing};

    const TEXTURE_BUFFER: u32 = 0x8C2A;
    const MAX_TEXTURE_BUFFER_SIZE: u32 = 0x8C2B;
    const RGBA8: u32 = 0x8058;
    const DEDICATED_MEMORY_OBJECT: u32 = 0x9581;
    const HANDLE_TYPE_OPAQUE_FD: u32 = 0x9586;
    const NUM_DEVICE_UUIDS: u32 = 0x9596;
    const DEVICE_UUID: u32 = 0x9597;
    const DRIVER_UUID: u32 = 0x9598;

    type Names = unsafe extern "system" fn(i32, *mut u32);
    type Delete = unsafe extern "system" fn(i32, *const u32);
    type Parameter = unsafe extern "system" fn(u32, u32, *const i32);
    type ImportMemory = unsafe extern "system" fn(u32, u64, u32, i32);
    type StorageMemory = unsafe extern "system" fn(u32, isize, u32, u64);
    type ImportSemaphore = unsafe extern "system" fn(u32, u32, i32);
    type Semaphore = unsafe extern "system" fn(u32, u32, *const u32, u32, *const u32, *const u32);
    type Uuid = unsafe extern "system" fn(u32, *mut u8);
    type IndexedUuid = unsafe extern "system" fn(u32, u32, *mut u8);
    type TexBuffer = unsafe extern "system" fn(u32, u32, u32);

    /// The functions, and what OpenGL draws with.
    pub(super) struct Interop {
        create_memory_objects: Names,
        delete_memory_objects: Delete,
        memory_object_parameter: Parameter,
        import_memory: ImportMemory,
        buffer_storage_memory: StorageMemory,
        gen_semaphores: Names,
        delete_semaphores: Delete,
        import_semaphore: ImportSemaphore,
        wait_semaphore: Semaphore,
        signal_semaphore: Semaphore,
        tex_buffer: TexBuffer,
        /// The most texels in a texture buffer.
        most: u64,
        pub(super) sharing: Sharing,
    }

    /// A buffer that was imported.
    pub(super) struct Imported {
        pub(super) id: u32,
        memory: u32,
        buffer: glow::Buffer,
        pub(super) texture: glow::Texture,
        ready: u32,
        released: u32,
        pub(super) size: u64,
    }

    impl Interop {
        /// The functions, where OpenGL has all that is needed: both extensions, and texture
        /// buffers (OpenGL 3.1, or 3.2 when embedded).
        ///
        /// # Safety
        /// The context has to be current, and `address` has to be its loader.
        pub(super) unsafe fn load(
            gl: &glow::Context,
            address: impl Fn(&CStr) -> *const c_void,
        ) -> Option<Self> {
            let has = gl.supported_extensions();
            let needs = ["GL_EXT_memory_object_fd", "GL_EXT_semaphore_fd"];
            let version = gl.version();
            let buffers = if version.is_embedded {
                (version.major, version.minor) >= (3, 2)
            } else {
                (version.major, version.minor) >= (3, 1)
            };
            if !buffers || !needs.iter().all(|name| has.contains(*name)) {
                return None;
            }
            macro_rules! load {
                ($name:literal, $kind:ty) => {{
                    let at = address($name);
                    if at.is_null() {
                        return None;
                    }
                    // SAFETY: OpenGL's loader gives this function, whose type is that of its
                    // specification.
                    unsafe { std::mem::transmute::<*const c_void, $kind>(at) }
                }};
            }
            let get_uuid = load!(c"glGetUnsignedBytevEXT", Uuid);
            let get_indexed_uuid = load!(c"glGetUnsignedBytei_vEXT", IndexedUuid);
            // SAFETY: the caller sees to it; each call writes one UUID of 16 bytes.
            let sharing = unsafe {
                let mut driver = [0; 16];
                get_uuid(DRIVER_UUID, driver.as_mut_ptr());
                let count = gl.get_parameter_i32(NUM_DEVICE_UUIDS).max(0) as u32;
                let devices = (0..count)
                    .map(|n| {
                        let mut device = [0; 16];
                        get_indexed_uuid(DEVICE_UUID, n, device.as_mut_ptr());
                        device
                    })
                    .collect();
                Sharing { devices, driver }
            };
            // SAFETY: as above.
            let most = unsafe { gl.get_parameter_i32(MAX_TEXTURE_BUFFER_SIZE) }.max(0) as u64;
            // SAFETY: as above.
            if unsafe { gl.get_error() } != glow::NO_ERROR || sharing.devices.is_empty() {
                return None;
            }
            Some(Self {
                create_memory_objects: load!(c"glCreateMemoryObjectsEXT", Names),
                delete_memory_objects: load!(c"glDeleteMemoryObjectsEXT", Delete),
                memory_object_parameter: load!(c"glMemoryObjectParameterivEXT", Parameter),
                import_memory: load!(c"glImportMemoryFdEXT", ImportMemory),
                buffer_storage_memory: load!(c"glBufferStorageMemEXT", StorageMemory),
                gen_semaphores: load!(c"glGenSemaphoresEXT", Names),
                delete_semaphores: load!(c"glDeleteSemaphoresEXT", Delete),
                import_semaphore: load!(c"glImportSemaphoreFdEXT", ImportSemaphore),
                wait_semaphore: load!(c"glWaitSemaphoreEXT", Semaphore),
                signal_semaphore: load!(c"glSignalSemaphoreEXT", Semaphore),
                tex_buffer: load!(c"glTexBuffer", TexBuffer),
                most,
                sharing,
            })
        }

        /// Imports a buffer, which takes its fds, as a texture buffer of RGBA8.
        ///
        /// # Safety
        /// The context has to be current.
        pub(super) unsafe fn import(
            &self,
            gl: &glow::Context,
            shared: SharedBuffer,
        ) -> Result<Imported, String> {
            let SharedBuffer { id, memory: fd, allocation, size, dedicated, ready, released } =
                shared;
            if size / 4 > self.most {
                return Err(format!("a texture buffer has at most {} texels here", self.most));
            }
            let length = isize::try_from(size).map_err(|_| "the buffer is too large")?;
            // SAFETY: the caller sees to it. Each name is made before it is used; each fd is
            // OpenGL's once it is imported, and is not used here again.
            unsafe {
                while gl.get_error() != glow::NO_ERROR {}
                let mut memory = 0;
                (self.create_memory_objects)(1, &mut memory);
                if dedicated {
                    (self.memory_object_parameter)(memory, DEDICATED_MEMORY_OBJECT, &1);
                }
                (self.import_memory)(memory, allocation, HANDLE_TYPE_OPAQUE_FD, fd.into_raw_fd());
                let buffer = gl.create_buffer()?;
                gl.bind_buffer(TEXTURE_BUFFER, Some(buffer));
                (self.buffer_storage_memory)(TEXTURE_BUFFER, length, memory, 0);
                gl.bind_buffer(TEXTURE_BUFFER, None);
                let texture = gl.create_texture()?;
                gl.bind_texture(TEXTURE_BUFFER, Some(texture));
                (self.tex_buffer)(TEXTURE_BUFFER, RGBA8, buffer.0.get());
                gl.bind_texture(TEXTURE_BUFFER, None);
                let mut semaphores = [0; 2];
                (self.gen_semaphores)(2, semaphores.as_mut_ptr());
                let [ready_name, released_name] = semaphores;
                (self.import_semaphore)(ready_name, HANDLE_TYPE_OPAQUE_FD, ready.into_raw_fd());
                (self.import_semaphore)(
                    released_name,
                    HANDLE_TYPE_OPAQUE_FD,
                    released.into_raw_fd(),
                );
                let imported = Imported {
                    id,
                    memory,
                    buffer,
                    texture,
                    ready: ready_name,
                    released: released_name,
                    size,
                };
                match gl.get_error() {
                    glow::NO_ERROR => Ok(imported),
                    e => {
                        self.delete(gl, imported);
                        Err(format!("OpenGL could not import buffer {id} (error {e:#x})"))
                    }
                }
            }
        }

        /// Deletes what was imported.
        ///
        /// # Safety
        /// The context has to be current, and no command that is still to run may use it.
        pub(super) unsafe fn delete(&self, gl: &glow::Context, imported: Imported) {
            // SAFETY: the caller sees to it.
            unsafe {
                gl.delete_texture(imported.texture);
                gl.delete_buffer(imported.buffer);
                (self.delete_memory_objects)(1, &imported.memory);
                (self.delete_semaphores)(2, [imported.ready, imported.released].as_ptr());
            }
        }

        /// Has the commands after this wait until the core's picture in the buffer is done.
        ///
        /// # Safety
        /// The context has to be current.
        pub(super) unsafe fn wait(&self, imported: &Imported) {
            let buffer = imported.buffer.0.get();
            // SAFETY: the caller sees to it; one buffer and no textures are named.
            unsafe {
                (self.wait_semaphore)(
                    imported.ready,
                    1,
                    &buffer,
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                );
            }
        }

        /// Gives the buffer back to the core after the commands before this.
        ///
        /// # Safety
        /// The context has to be current.
        pub(super) unsafe fn signal(&self, imported: &Imported) {
            let buffer = imported.buffer.0.get();
            // SAFETY: the caller sees to it; one buffer and no textures are named.
            unsafe {
                (self.signal_semaphore)(
                    imported.released,
                    1,
                    &buffer,
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                );
            }
        }
    }
}
