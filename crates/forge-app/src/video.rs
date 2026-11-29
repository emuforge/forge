//! The window, its picture and what is over it, with OpenGL.
//!
//! The picture is copied to four times its size without smoothing, and from there to the
//! window's size with it, which keeps its dots sharp and even at any size. The menu and
//! messages are one image with straight alpha that is blended over it, as in xbemu. This is
//! the one module with `unsafe`, as every call to OpenGL is.
#![allow(unsafe_code)]

use std::error::Error;
use std::num::NonZeroU32;

use forge_menu::canvas_size;
use glow::HasContext;
use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext};
use glutin::display::GetGlDisplay;
use glutin::prelude::*;
use glutin::surface::{Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use glutin_winit::DisplayBuilder;
use winit::dpi::LogicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::raw_window_handle::HasWindowHandle;
use winit::window::{Fullscreen, Window};

/// How many times its size the picture is copied to.
const LARGE: i32 = 4;
/// The menu's shape.
const MENU: f64 = 4.0 / 3.0;

/// Draws a texture over the whole viewport. It needs no vertices.
const VERTEX: &str = "
out vec2 at;
void main() {
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    at = vec2(corner.x, 1.0 - corner.y);
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}";
const FRAGMENT: &str = "
in vec2 at;
out vec4 color;
uniform sampler2D image;
void main() { color = texture(image, at); }";

/// A place in the window: its left and bottom edges, as OpenGL counts them, and its size.
type Place = [i32; 4];

/// A window with a picture, and perhaps something over it.
pub struct Video {
    gl: glow::Context,
    /// The picture's size.
    size: (u32, u32),
    /// The picture as it is, and larger.
    buffers: [glow::Framebuffer; 2],
    pictures: [glow::Texture; 2],
    overlay: glow::Texture,
    program: glow::Program,
    /// Nothing is in it, but OpenGL asks for one.
    vertices: glow::VertexArray,
    overlay_is_on: bool,
    /// The picture's width for its height, or the window's shape.
    shape: Option<f64>,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    /// The window. It is dropped last, as the others use it.
    pub window: Window,
}

/// Where something of this shape is in a window: in the middle, and as large as it can be.
/// Without a shape, it is all of the window.
fn place(width: u32, height: u32, shape: Option<f64>) -> Place {
    let (w, h) = (f64::from(width), f64::from(height));
    let (pw, ph) = match shape {
        Some(shape) if w / h > shape => (h * shape, h),
        Some(shape) => (w, w / shape),
        None => (w, h),
    };
    [(w - pw) / 2.0, (h - ph) / 2.0, pw, ph].map(|v| v.round() as i32)
}

/// Where the menu is: over the picture, so that it keeps its place and size, or in its own shape
/// where the picture is narrower, so that its letters are not squeezed.
fn place_overlay(width: u32, height: u32, shape: Option<f64>) -> Place {
    let shape = shape.map(|shape| shape.max(MENU));
    match shape {
        None if f64::from(width) < f64::from(height) * MENU => place(width, height, Some(MENU)),
        shape => place(width, height, shape),
    }
}

/// Which dot of a picture of this size is at a point of the window, counted from its top left
/// corner. It can be outside of the picture.
fn dot_at(place: Place, size: (u32, u32), (x, y): (f64, f64)) -> (i32, i32) {
    // The picture is in the middle, so it is as far from the top as from the bottom.
    let [left, top, w, h] = place.map(f64::from);
    let dot =
        |at: f64, length: f64, dots: u32| (at / length.max(1.0) * f64::from(dots)).floor() as i32;
    (dot(x - left, w, size.0), dot(y - top, h, size.1))
}

impl Video {
    /// Opens a window for pictures of this size.
    pub fn new(
        events: &ActiveEventLoop,
        title: &str,
        size: (u32, u32),
        fullscreen: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let attributes = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(960, 720))
            .with_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
        let (window, config) = DisplayBuilder::new()
            .with_window_attributes(Some(attributes))
            .build(events, ConfigTemplateBuilder::new(), |mut all| {
                all.next().expect("glutin gives at least one configuration")
            })?;
        let window = window.ok_or("no window")?;
        let handle = window.window_handle()?.as_raw();
        let display = config.display();
        let desktop = ContextAttributesBuilder::new().build(Some(handle));
        let embedded = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(None))
            .build(Some(handle));
        let inner = window.inner_size();
        let attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            handle,
            at_least_one(inner.width),
            at_least_one(inner.height),
        );
        // SAFETY: the handle is this window's, which is dropped after the surface and the
        // context: fields are dropped in the order they are declared.
        let (context, surface) = unsafe {
            let context = display
                .create_context(&config, &desktop)
                .or_else(|_| display.create_context(&config, &embedded))?;
            (context, display.create_window_surface(&config, &attributes)?)
        };
        let context = context.make_current(&surface)?;
        // SAFETY: the context is current on this thread, and stays so. What is made here is only
        // used with it.
        unsafe {
            let gl =
                glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name));
            let mut made = Vec::new();
            for scale in [1, LARGE] {
                let texture = texture(&gl)?;
                let (w, h) = (size.0 as i32 * scale, size.1 as i32 * scale);
                allocate(&gl, w, h, None);
                let buffer = gl.create_framebuffer()?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(buffer));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                    return Err("OpenGL cannot draw to a texture".into());
                }
                made.push((buffer, texture));
            }
            let renderer = gl.get_parameter_string(glow::RENDERER);
            let version = gl.get_parameter_string(glow::VERSION);
            log::info!(target: "video", "{renderer}, OpenGL {version}");
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            // Straight alpha. The window's own alpha stays as it is, or the desktop would be
            // seen through the menu where windows can be transparent.
            gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ZERO,
                glow::ONE,
            );
            Ok(Self {
                size,
                buffers: [made[0].0, made[1].0],
                pictures: [made[0].1, made[1].1],
                overlay: texture(&gl)?,
                program: program(&gl)?,
                vertices: gl.create_vertex_array()?,
                overlay_is_on: false,
                shape: None,
                gl,
                surface,
                context,
                window,
            })
        }
    }

    /// Follows the window's new size.
    pub fn resize(&self, width: u32, height: u32) {
        self.surface.resize(&self.context, at_least_one(width), at_least_one(height));
    }

    /// Whether the window fills its screen.
    pub fn is_fullscreen(&self) -> bool {
        self.window.fullscreen().is_some()
    }

    /// Makes the window fill its screen, or not. The pointer stays, for a double click.
    pub fn set_fullscreen(&self, full: bool) {
        self.window.set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
    }

    /// Sets whether showing a picture waits for the screen. Without it, the game alone keeps the
    /// time.
    pub fn set_vsync(&self, on: bool) {
        let interval =
            if on { SwapInterval::Wait(NonZeroU32::MIN) } else { SwapInterval::DontWait };
        if let Err(e) = self.surface.set_swap_interval(&self.context, interval) {
            log::warn!(target: "video", "cannot turn VSync {}: {e}", if on { "on" } else { "off" });
        }
    }

    /// Sets the picture's width for its height. `None` is the window's shape.
    pub fn set_shape(&mut self, shape: Option<f64>) {
        self.shape = shape;
    }

    /// Sets the size of the pictures from now on, for a console that changes it. The next
    /// [`Video::show`] has to have a picture. Its shape stays as it is.
    pub fn set_size(&mut self, size: (u32, u32)) {
        if self.size == size {
            return;
        }
        self.size = size;
        for (scale, texture) in [1, LARGE].into_iter().zip(self.pictures) {
            // SAFETY: the context is current, and the texture was made with it. It gets a size
            // and no image.
            unsafe {
                self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                allocate(&self.gl, size.0 as i32 * scale, size.1 as i32 * scale, None);
            }
        }
    }

    /// Which dot of the picture is at this point of the window, for light guns and others that
    /// point. It can be outside of the picture.
    pub fn dot_at(&self, point: (f64, f64)) -> (i32, i32) {
        let window = self.window.inner_size();
        dot_at(place(window.width, window.height, self.shape), self.size, point)
    }

    /// How large the image over the picture has to be now.
    pub fn overlay_size(&self) -> (u32, u32) {
        let window = self.window.inner_size();
        if window.width == 0 || window.height == 0 {
            return canvas_size(0, 0);
        }
        let [_, _, w, h] = place_overlay(window.width, window.height, self.shape);
        canvas_size(w.unsigned_abs(), h.unsigned_abs())
    }

    /// Shows this image over the picture from now on, or none. It has four bytes for each dot.
    pub fn set_overlay(&mut self, image: Option<(&[u8], (u32, u32))>) {
        self.overlay_is_on = image.is_some();
        let Some((rgba, (width, height))) = image else { return };
        assert_eq!(rgba.len(), width as usize * height as usize * 4);
        // SAFETY: the context is current, the texture was made with it, and the image has as
        // many bytes as OpenGL reads.
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.overlay));
            allocate(&self.gl, width as i32, height as i32, Some(rgba));
        }
    }

    /// Shows a new picture, or the last one again, with what is over it.
    pub fn show(&self, rgba: Option<&[u8]>) {
        if !self.draw(rgba) {
            return;
        }
        self.window.pre_present_notify();
        if let Err(e) = self.surface.swap_buffers(&self.context) {
            log::error!(target: "video", "cannot show the picture: {e}");
        }
    }

    /// The last picture as it is in the window, with what is over it: its size, and three bytes
    /// for each dot.
    pub fn capture(&self) -> Option<((u32, u32), Vec<u8>)> {
        if !self.draw(None) {
            return None;
        }
        let window = self.window.inner_size();
        let place = if self.overlay_is_on { place_overlay } else { place };
        let [x, y, w, h] = place(window.width, window.height, self.shape);
        let (width, height) = (w.unsigned_abs(), h.unsigned_abs());
        let line = width as usize * 3;
        let mut rgb = vec![0; line * height as usize];
        // SAFETY: the context is current, and there is room for all that OpenGL writes: three
        // bytes for each dot, without anything between the lines.
        unsafe {
            self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            let pixels = glow::PixelPackData::Slice(Some(&mut rgb));
            self.gl.read_pixels(x, y, w, h, glow::RGB, glow::UNSIGNED_BYTE, pixels);
        }
        // OpenGL starts with the bottom line.
        let rgb = rgb.chunks_exact(line.max(1)).rev().flatten().copied().collect();
        Some(((width, height), rgb))
    }

    /// Draws all of the window, unless it has no size now.
    fn draw(&self, rgba: Option<&[u8]>) -> bool {
        let window = self.window.inner_size();
        if window.width == 0 || window.height == 0 {
            return false;
        }
        let [x, y, pw, ph] = place(window.width, window.height, self.shape);
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        let (lw, lh) = (w * LARGE, h * LARGE);
        let gl = &self.gl;
        // SAFETY: the context is current, everything used was made with it, and the picture has
        // as many bytes as OpenGL reads, which is checked first.
        unsafe {
            if let Some(rgba) = rgba {
                assert_eq!(rgba.len(), self.size.0 as usize * self.size.1 as usize * 4);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.pictures[0]));
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    w,
                    h,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(rgba)),
                );
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.buffers[0]));
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.buffers[1]));
                let bits = glow::COLOR_BUFFER_BIT;
                gl.blit_framebuffer(0, 0, w, h, 0, 0, lw, lh, bits, glow::NEAREST);
            }
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.buffers[1]));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            gl.clear(glow::COLOR_BUFFER_BIT);
            // The picture's first line is its top one, and OpenGL's is the window's bottom one.
            let bits = glow::COLOR_BUFFER_BIT;
            gl.blit_framebuffer(0, lh, lw, 0, x, y, x + pw, y + ph, bits, glow::LINEAR);
            if self.overlay_is_on {
                let [x, y, w, h] = place_overlay(window.width, window.height, self.shape);
                gl.viewport(x, y, w, h);
                gl.enable(glow::BLEND);
                gl.use_program(Some(self.program));
                gl.bind_vertex_array(Some(self.vertices));
                gl.bind_texture(glow::TEXTURE_2D, Some(self.overlay));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.disable(glow::BLEND);
            }
        }
        true
    }

    /// Whether OpenGL has had an error, for checks.
    pub fn error(&self) -> Option<u32> {
        // SAFETY: the context is current.
        match unsafe { self.gl.get_error() } {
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

/// Makes the program that draws what is over the picture.
///
/// # Safety
/// The context has to be current.
unsafe fn program(gl: &glow::Context) -> Result<glow::Program, String> {
    // SAFETY: the caller sees to it.
    unsafe {
        let version = if gl.version().is_embedded {
            "#version 300 es\nprecision mediump float;"
        } else {
            "#version 330 core"
        };
        let program = gl.create_program()?;
        for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{version}{source}"));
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

fn at_least_one(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_in_the_middle_in_its_shape() {
        assert_eq!(place(1920, 1080, Some(MENU)), [240, 0, 1440, 1080]);
        assert_eq!(place(960, 720, Some(MENU)), [0, 0, 960, 720]);
        assert_eq!(place(1920, 1080, None), [0, 0, 1920, 1080]);
        let [x, y, w, h] = place(1000, 2000, Some(MENU));
        assert_eq!((x, y, w, h), (0, 625, 1000, 750));
    }

    #[test]
    fn a_point_of_the_window_is_a_dot_of_the_picture_or_outside_of_it() {
        let place = place(1920, 1080, Some(MENU));
        let dot = |x, y| dot_at(place, (256, 240), (x, y));
        assert_eq!((dot(240.0, 0.0), dot(1679.9, 1079.9)), ((0, 0), (255, 239)));
        assert_eq!(dot(960.0, 540.0), (128, 120));
        assert_eq!((dot(239.0, 0.0).0, dot(1680.0, 0.0).0), (-1, 256));
        assert_eq!(dot_at([0; 4], (256, 240), (0.0, 0.0)), (0, 0), "a window without a size");
    }

    #[test]
    fn the_menu_is_over_the_picture_unless_that_is_too_narrow_for_it() {
        for (shape, same) in [(Some(MENU), true), (Some(16.0 / 9.0), true), (None, true)] {
            let places = (place(1920, 1080, shape), place_overlay(1920, 1080, shape));
            assert_eq!(places.0 == places.1, same, "{shape:?}");
        }
        assert_eq!(place_overlay(1920, 1080, Some(1.0)), [240, 0, 1440, 1080]);
        assert_eq!(place_overlay(600, 900, None), [0, 225, 600, 450]);
    }
}
