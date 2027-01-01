//! **Pictures in dma-bufs** ([`HardwarePicture`]), drawn from where they are: the luma and the chroma
//! are each an `EGLImage` that a texture stands for, and their colors are worked out here, so that
//! they are what the processor would have made of them.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use glow::HasContext;

use super::{PictureProgram, picture_program};
use crate::screen::{HardwarePicture, HardwarePlane};

// EGL's names (`EGL_EXT_image_dma_buf_import` and its modifiers).
const EXTENSIONS: i32 = 0x3055;
const NONE: i32 = 0x3038;
const LINUX_DMA_BUF: u32 = 0x3270;
const WIDTH: i32 = 0x3057;
const HEIGHT: i32 = 0x3056;
const FOURCC: i32 = 0x3271;
const FD: i32 = 0x3272;
const OFFSET: i32 = 0x3273;
const PITCH: i32 = 0x3274;
const MODIFIER_LO: i32 = 0x3443;
const MODIFIER_HI: i32 = 0x3444;
/// `DRM_FORMAT_MOD_INVALID`: the maker does not say how the dots lie.
const UNSAID: u64 = 0x00ff_ffff_ffff_ffff;

/// The pictures that the GPU may still be drawing before the app waits for it.
const BEHIND: usize = 2;

/// BT.709's luma and chroma to red, green and blue.
const FETCH: &str = "uniform highp sampler2D luma;
uniform highp sampler2D chroma;
uniform bool full;
vec4 fetch(ivec2 at) {
    float l = texelFetch(luma, at, 0).r * 255.0;
    vec2 c = (texelFetch(chroma, at / 2, 0).rg * 255.0 - 128.0) / (full ? 255.0 : 224.0);
    float y = full ? l / 255.0 : max(l - 16.0, 0.0) / 219.0;
    vec3 rgb = vec3(y + 1.5748 * c.y, y - 0.187324 * c.x - 0.468124 * c.y, y + 1.8556 * c.x);
    return vec4(clamp(rgb, 0.0, 1.0), 1.0);
}";

type Display = *mut c_void;
type Image = *mut c_void;

/// EGL's and OpenGL's functions for it, which neither glutin nor glow has.
struct Functions {
    create_image:
        unsafe extern "system" fn(Display, *mut c_void, u32, *mut c_void, *const i32) -> Image,
    destroy_image: unsafe extern "system" fn(Display, Image) -> u32,
    texture_from: unsafe extern "system" fn(u32, Image),
}

/// A picture with its textures.
struct Shown {
    picture: HardwarePicture,
    textures: [glow::Texture; 2],
}

/// What draws such pictures. It is made with the first of them.
pub(super) struct Hardware {
    egl: Functions,
    display: Display,
    program: PictureProgram,
    full: Option<glow::UniformLocation>,
    shown: Option<Shown>,
    /// Those before it that the GPU may still be reading, oldest first.
    behind: Vec<(Shown, glow::Fence)>,
    /// Textures that no picture has.
    spare: Vec<[glow::Texture; 2]>,
}

impl Hardware {
    /// # Errors
    /// OpenGL or EGL is without what this needs.
    ///
    /// # Safety
    /// The context has to be current and EGL's, and `address` has to be its loader.
    pub(super) unsafe fn load(
        gl: &glow::Context,
        address: impl Fn(&CStr) -> *const c_void,
    ) -> Result<Self, String> {
        macro_rules! load {
            ($name:literal, $kind:ty) => {{
                let at = address($name);
                if at.is_null() {
                    return Err(format!("no {}", $name.to_string_lossy()));
                }
                // SAFETY: the loader gives this function, whose type is that of its specification.
                unsafe { std::mem::transmute_copy::<*const c_void, $kind>(&at) }
            }};
        }
        let current = load!(c"eglGetCurrentDisplay", unsafe extern "system" fn() -> Display);
        let query =
            load!(c"eglQueryString", unsafe extern "system" fn(Display, i32) -> *const c_char);
        // SAFETY: a context is current, so there is a display, whose string is EGL's own.
        let (display, has) = unsafe {
            let display = current();
            let has = query(display, EXTENSIONS);
            if has.is_null() {
                return Err("EGL does not say what it has".into());
            }
            (display, CStr::from_ptr(has).to_string_lossy())
        };
        let has = |name: &str| has.split(' ').any(|n| n == name);
        for name in [
            "EGL_KHR_image_base",
            "EGL_EXT_image_dma_buf_import",
            "EGL_EXT_image_dma_buf_import_modifiers",
        ] {
            if !has(name) {
                return Err(format!("no {name}"));
            }
        }
        if !gl.supported_extensions().contains("GL_OES_EGL_image") {
            return Err("no GL_OES_EGL_image".into());
        }
        let egl = Functions {
            create_image: load!(c"eglCreateImageKHR", _),
            destroy_image: load!(c"eglDestroyImageKHR", _),
            texture_from: load!(c"glEGLImageTargetTexture2DOES", _),
        };
        // SAFETY: the context is current.
        let (program, full) = unsafe {
            let program = picture_program(gl, FETCH)?;
            gl.use_program(Some(program.program));
            let at = |name| gl.get_uniform_location(program.program, name);
            gl.uniform_1_i32(at("luma").as_ref(), 0);
            gl.uniform_1_i32(at("chroma").as_ref(), 1);
            let full = at("full");
            (program, full)
        };
        log::info!(target: "video", "pictures on the GPU, from dma-bufs");
        Ok(Self { egl, display, program, full, shown: None, behind: Vec::new(), spare: Vec::new() })
    }

    /// Draws this picture from now on, and gives back the one before once the GPU is done with it.
    ///
    /// # Errors
    /// EGL or OpenGL does not take its memory.
    ///
    /// # Safety
    /// The context has to be current, and the picture has to be what [`HardwarePicture`] says.
    pub(super) unsafe fn show(
        &mut self,
        gl: &glow::Context,
        picture: HardwarePicture,
    ) -> Result<(), String> {
        // SAFETY: the caller sees to it.
        unsafe {
            self.give_back(gl);
            let textures = match self.spare.pop() {
                Some(textures) => textures,
                None => Self::textures(gl)?,
            };
            let (w, h) = picture.size;
            let sizes = [(w, h), (w.div_ceil(2), h.div_ceil(2))];
            let mut taken = Ok(());
            for ((plane, size), texture) in picture.planes.iter().zip(sizes).zip(textures) {
                taken = taken.and_then(|()| self.point(gl, texture, plane, size));
            }
            if let Err(why) = taken {
                self.spare.push(textures);
                return Err(why);
            }
            self.shown = Some(Shown { picture, textures });
        }
        Ok(())
    }

    /// Two textures whose dots are read one by one.
    ///
    /// # Safety
    /// The context has to be current.
    unsafe fn textures(gl: &glow::Context) -> Result<[glow::Texture; 2], String> {
        // SAFETY: the caller sees to it.
        unsafe {
            let textures = [gl.create_texture()?, gl.create_texture()?];
            for texture in textures {
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                for (name, value) in [
                    (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                    (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                    (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                    (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                ] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
                }
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            Ok(textures)
        }
    }

    /// Has a texture stand for a plane.
    ///
    /// # Safety
    /// As [`Hardware::show`].
    unsafe fn point(
        &self,
        gl: &glow::Context,
        texture: glow::Texture,
        plane: &HardwarePlane,
        (width, height): (u32, u32),
    ) -> Result<(), String> {
        // Another GPU than the one that made it would read the dots in the wrong order.
        if plane.modifier == UNSAID {
            return Err("the picture's maker does not say how its dots lie".into());
        }
        let attributes = [
            WIDTH,
            width as i32,
            HEIGHT,
            height as i32,
            FOURCC,
            plane.format as i32,
            FD,
            plane.fd,
            OFFSET,
            plane.offset as i32,
            PITCH,
            plane.pitch as i32,
            MODIFIER_LO,
            plane.modifier as u32 as i32,
            MODIFIER_HI,
            (plane.modifier >> 32) as i32,
            NONE,
        ];
        // SAFETY: the caller sees to it. The texture keeps the memory once the image is gone.
        unsafe {
            let image = (self.egl.create_image)(
                self.display,
                ptr::null_mut(),
                LINUX_DMA_BUF,
                ptr::null_mut(),
                attributes.as_ptr(),
            );
            if image.is_null() {
                return Err(format!(
                    "EGL does not take the picture's memory (layout {:#x})",
                    plane.modifier
                ));
            }
            while gl.get_error() != glow::NO_ERROR {}
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            (self.egl.texture_from)(glow::TEXTURE_2D, image);
            let error = gl.get_error();
            gl.bind_texture(glow::TEXTURE_2D, None);
            (self.egl.destroy_image)(self.display, image);
            if error != glow::NO_ERROR {
                return Err(format!("OpenGL does not take the picture's memory ({error:#x})"));
            }
        }
        Ok(())
    }

    /// Stops showing the picture that is shown, and lets go of those that the GPU has drawn.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn give_back(&mut self, gl: &glow::Context) {
        const WAIT_NS: i32 = 100_000_000;
        // SAFETY: the caller sees to it.
        unsafe {
            if let Some(shown) = self.shown.take() {
                match gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) {
                    Ok(fence) => self.behind.push((shown, fence)),
                    Err(_) => {
                        gl.finish();
                        self.spare.push(shown.textures);
                    }
                }
            }
            while let Some((_, fence)) = self.behind.first() {
                let wait = if self.behind.len() > BEHIND { WAIT_NS } else { 0 };
                let done = gl.client_wait_sync(*fence, glow::SYNC_FLUSH_COMMANDS_BIT, wait);
                if done == glow::TIMEOUT_EXPIRED && wait == 0 {
                    break;
                }
                let (shown, fence) = self.behind.remove(0);
                gl.delete_sync(fence);
                self.spare.push(shown.textures);
            }
        }
    }

    /// Waits for the GPU to finish drawing and immediately releases every held DMA-BUF frame
    /// (both currently shown and behind fences) back to its owner.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn clear(&mut self, gl: &glow::Context) {
        // SAFETY: the caller sees to it.
        unsafe {
            gl.finish();
            if let Some(shown) = self.shown.take() {
                self.spare.push(shown.textures);
            }
            for (shown, fence) in self.behind.drain(..) {
                gl.delete_sync(fence);
                self.spare.push(shown.textures);
            }
        }
    }

    /// Binds what draws the picture that is shown, if one is.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn bind(&self, gl: &glow::Context) -> Option<&PictureProgram> {
        let Shown { picture, textures } = self.shown.as_ref()?;
        // SAFETY: the caller sees to it, and everything used was made with this context.
        unsafe {
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(textures[1]));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(textures[0]));
            gl.use_program(Some(self.program.program));
            gl.uniform_1_i32(self.full.as_ref(), picture.full_range.into());
        }
        Some(&self.program)
    }

    /// Gives back and deletes all that it has.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn delete(mut self, gl: &glow::Context) {
        // SAFETY: the caller sees to it.
        unsafe {
            gl.finish();
            for (shown, fence) in self.behind.drain(..) {
                gl.delete_sync(fence);
                self.spare.push(shown.textures);
            }
            self.spare.extend(self.shown.take().map(|s| s.textures));
            for texture in self.spare.drain(..).flatten() {
                gl.delete_texture(texture);
            }
            gl.delete_program(self.program.program);
        }
    }
}
