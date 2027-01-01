//! **Pictures in Android's shared graphics memory** ([`HardwarePicture`]), drawn from where they are:
//! each `AHardwareBuffer` is an `EGLImage` that a texture (`GL_TEXTURE_EXTERNAL_OES`) stands for.
//!
//! Their colors are worked out here, from the luma and chroma as they were coded
//! (`GL_EXT_YUV_target`), so that they are what the CPU would have made of them. Where OpenGL gives
//! only what the driver makes of them (`GL_OES_EGL_image_external_essl3`), that is what is drawn.

use std::ffi::{CStr, c_char, c_void};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::ptr;

use glow::HasContext;
use ndk::hardware_buffer::HardwareBufferRef;

use super::{PictureProgram, picture_program};
use crate::screen::HardwarePicture;

const TEXTURE_EXTERNAL: u32 = 0x8D65;
const EXTENSIONS: i32 = 0x3055;
const NONE: i32 = 0x3038;
const NATIVE_BUFFER: u32 = 0x3140;
const IMAGE_PRESERVED: i32 = 0x30D2;
const SYNC_NATIVE_FENCE: u32 = 0x3144;
const SYNC_NATIVE_FENCE_FD: i32 = 0x3145;

/// The pictures after which a buffer that did not come again is let go: more than a decoder has.
const KEEP: u64 = 64;

/// The dots as they were coded, BT.709, to red, green and blue.
const FROM_CODED: &str = "#extension GL_EXT_YUV_target : require
uniform highp __samplerExternal2DY2YEXT image;
uniform ivec2 corner;
uniform bool full;
vec4 fetch(ivec2 at) {
    vec3 yuv = texelFetch(image, at + corner, 0).rgb * 255.0;
    float y = full ? yuv.x / 255.0 : max(yuv.x - 16.0, 0.0) / 219.0;
    vec2 c = (yuv.yz - 128.0) / (full ? 255.0 : 224.0);
    vec3 rgb = vec3(y + 1.5748 * c.y, y - 0.187324 * c.x - 0.468124 * c.y, y + 1.8556 * c.x);
    return vec4(clamp(rgb, 0.0, 1.0), 1.0);
}";

/// The dots as the driver makes them.
const FROM_DRIVER: &str = "#extension GL_OES_EGL_image_external_essl3 : require
uniform highp samplerExternalOES image;
uniform ivec2 corner;
vec4 fetch(ivec2 at) { return texelFetch(image, at + corner, 0); }";

type Display = *mut c_void;
type Image = *mut c_void;
type Sync = *mut c_void;

/// EGL's and OpenGL's functions for it, which neither glutin nor glow has.
struct Functions {
    client_buffer: unsafe extern "system" fn(*const c_void) -> *mut c_void,
    create_image:
        unsafe extern "system" fn(Display, *mut c_void, u32, *mut c_void, *const i32) -> Image,
    destroy_image: unsafe extern "system" fn(Display, Image) -> u32,
    texture_from: unsafe extern "system" fn(u32, Image),
    create_sync: unsafe extern "system" fn(Display, u32, *const i32) -> Sync,
    destroy_sync: unsafe extern "system" fn(Display, Sync) -> u32,
    wait_sync: unsafe extern "system" fn(Display, Sync, i32) -> i32,
    fence_of: unsafe extern "system" fn(Display, Sync) -> i32,
}

/// A buffer that came, with its texture.
struct Kept {
    buffer: HardwareBufferRef,
    image: Image,
    texture: glow::Texture,
    /// The last picture that was in it.
    at: u64,
}

/// Compiled `GL_EXT_YUV_target` program for BT.709 YUV buffers.
struct YuvProgram {
    program: PictureProgram,
    corner: Option<glow::UniformLocation>,
    full: Option<glow::UniformLocation>,
}

/// Compiled `GL_OES_EGL_image_external_essl3` program for RGBA8 or driver-converted buffers.
struct DriverProgram {
    program: PictureProgram,
    corner: Option<glow::UniformLocation>,
}

/// What draws such pictures. It is made with the first of them.
pub(super) struct Hardware {
    egl: Functions,
    display: Display,
    yuv: Option<YuvProgram>,
    driver: Option<DriverProgram>,
    kept: Vec<Kept>,
    /// The pictures so far.
    count: u64,
    /// The one that is drawn now, with its texture.
    shown: Option<(HardwarePicture, glow::Texture)>,
}

impl Hardware {
    /// # Errors
    /// OpenGL or EGL is without what this needs.
    ///
    /// # Safety
    /// The context has to be current, and `address` has to be its loader.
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
        for name in [
            "EGL_KHR_image_base",
            "EGL_ANDROID_get_native_client_buffer",
            "EGL_ANDROID_image_native_buffer",
            "EGL_ANDROID_native_fence_sync",
            "EGL_KHR_wait_sync",
        ] {
            if !has.split(' ').any(|n| n == name) {
                return Err(format!("no {name}"));
            }
        }
        let egl = Functions {
            client_buffer: load!(c"eglGetNativeClientBufferANDROID", _),
            create_image: load!(c"eglCreateImageKHR", _),
            destroy_image: load!(c"eglDestroyImageKHR", _),
            texture_from: load!(c"glEGLImageTargetTexture2DOES", _),
            create_sync: load!(c"eglCreateSyncKHR", _),
            destroy_sync: load!(c"eglDestroySyncKHR", _),
            wait_sync: load!(c"eglWaitSyncKHR", _),
            fence_of: load!(c"eglDupNativeFenceFDANDROID", _),
        };
        let extensions = gl.supported_extensions();
        let yuv = if extensions.contains("GL_EXT_YUV_target") {
            // SAFETY: the context is current.
            match unsafe { picture_program(gl, FROM_CODED) } {
                Ok(program) => {
                    // SAFETY: as above.
                    let (corner, full) = unsafe {
                        (
                            gl.get_uniform_location(program.program, "corner"),
                            gl.get_uniform_location(program.program, "full"),
                        )
                    };
                    Some(YuvProgram { program, corner, full })
                }
                Err(e) => {
                    log::warn!(target: "video", "GL_EXT_YUV_target: {e}");
                    None
                }
            }
        } else {
            None
        };
        let driver = if extensions.contains("GL_OES_EGL_image_external_essl3") {
            // SAFETY: the context is current.
            match unsafe { picture_program(gl, FROM_DRIVER) } {
                Ok(program) => {
                    // SAFETY: as above.
                    let corner = unsafe { gl.get_uniform_location(program.program, "corner") };
                    Some(DriverProgram { program, corner })
                }
                Err(e) => {
                    log::warn!(target: "video", "GL_OES_EGL_image_external_essl3: {e}");
                    None
                }
            }
        } else {
            None
        };
        if yuv.is_none() && driver.is_none() {
            return Err("OpenGL has no textures of such pictures".to_owned());
        }
        log::info!(
            target: "video",
            "pictures on the GPU (yuv={}, rgba={})",
            yuv.is_some(),
            driver.is_some()
        );
        Ok(Self { egl, display, yuv, driver, kept: Vec::new(), count: 0, shown: None })
    }

    /// Draws this picture from now on, once the GPU of whoever made it is done with it, and gives
    /// back the one before.
    ///
    /// # Errors
    /// EGL or OpenGL does not take its buffer.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn show(
        &mut self,
        gl: &glow::Context,
        mut picture: HardwarePicture,
    ) -> Result<(), String> {
        if picture.rgba && self.driver.is_none() {
            (picture.give_back)(None);
            return Err(
                "OpenGL has no GL_OES_EGL_image_external_essl3 for RGBA hardware pictures".into()
            );
        }
        // SAFETY: the caller sees to it.
        unsafe {
            self.give_back(gl);
            self.count += 1;
            let texture = match self.texture(gl, &picture.buffer) {
                Ok(t) => t,
                Err(e) => {
                    (picture.give_back)(None);
                    return Err(e);
                }
            };
            if let Some(fence) = picture.ready.take()
                && let Err(e) = self.wait(fence)
            {
                (picture.give_back)(None);
                return Err(e);
            }
            self.shown = Some((picture, texture));
        }
        Ok(())
    }

    /// The texture of a buffer.
    ///
    /// # Safety
    /// As [`Hardware::show`].
    unsafe fn texture(
        &mut self,
        gl: &glow::Context,
        buffer: &HardwareBufferRef,
    ) -> Result<glow::Texture, String> {
        let count = self.count;
        if let Some(kept) = self.kept.iter_mut().find(|k| k.buffer.as_ptr() == buffer.as_ptr()) {
            kept.at = count;
            return Ok(kept.texture);
        }
        // SAFETY: the caller sees to it: what is deleted was made with this context, and the
        // reference keeps the buffer for as long as its image.
        unsafe {
            for old in self.kept.extract_if(.., |k| k.at + KEEP < count) {
                gl.delete_texture(old.texture);
                (self.egl.destroy_image)(self.display, old.image);
            }
            let buffer = buffer.clone();
            let client = (self.egl.client_buffer)(buffer.as_ptr().cast());
            let attributes = [IMAGE_PRESERVED, 1, NONE];
            let image = (self.egl.create_image)(
                self.display,
                ptr::null_mut(),
                NATIVE_BUFFER,
                client,
                attributes.as_ptr(),
            );
            if image.is_null() {
                return Err("EGL does not take the picture's buffer".into());
            }
            while gl.get_error() != glow::NO_ERROR {}
            let texture = gl.create_texture().inspect_err(|_| {
                (self.egl.destroy_image)(self.display, image);
            })?;
            gl.bind_texture(TEXTURE_EXTERNAL, Some(texture));
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(TEXTURE_EXTERNAL, name, value as i32);
            }
            (self.egl.texture_from)(TEXTURE_EXTERNAL, image);
            gl.bind_texture(TEXTURE_EXTERNAL, None);
            let error = gl.get_error();
            if error != glow::NO_ERROR {
                gl.delete_texture(texture);
                (self.egl.destroy_image)(self.display, image);
                return Err(format!("OpenGL does not take the picture's buffer ({error:#x})"));
            }
            self.kept.push(Kept { buffer, image, texture, at: count });
            Ok(texture)
        }
    }

    /// Has the GPU wait for a fence before the commands after this.
    ///
    /// # Safety
    /// The context has to be current.
    unsafe fn wait(&self, fence: OwnedFd) -> Result<(), String> {
        let fd = fence.into_raw_fd();
        let attributes = [SYNC_NATIVE_FENCE_FD, fd, NONE];
        // SAFETY: the caller sees to it. The fd is EGL's once there is a sync.
        unsafe {
            let sync = (self.egl.create_sync)(self.display, SYNC_NATIVE_FENCE, attributes.as_ptr());
            if sync.is_null() {
                drop(OwnedFd::from_raw_fd(fd));
                return Err("EGL does not take the picture's fence".into());
            }
            (self.egl.wait_sync)(self.display, sync, 0);
            (self.egl.destroy_sync)(self.display, sync);
        }
        Ok(())
    }

    /// Gives the picture that is shown back, with a fence for the commands that drew it.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn give_back(&mut self, gl: &glow::Context) {
        let Some((picture, _)) = self.shown.take() else { return };
        // SAFETY: the caller sees to it.
        let fence = unsafe {
            let sync = (self.egl.create_sync)(self.display, SYNC_NATIVE_FENCE, ptr::null());
            // The fence has an fd once the commands before it are on their way.
            gl.flush();
            if sync.is_null() {
                None
            } else {
                let fd = (self.egl.fence_of)(self.display, sync);
                (self.egl.destroy_sync)(self.display, sync);
                (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
            }
        };
        if fence.is_none() {
            // SAFETY: as above.
            unsafe { gl.finish() };
        }
        (picture.give_back)(fence);
    }

    /// Waits for the GPU to finish drawing, gives back the shown picture, and releases all
    /// cached `EGLImage` / `AHardwareBuffer` textures from the ended session.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn clear(&mut self, gl: &glow::Context) {
        // SAFETY: the caller sees to it.
        unsafe {
            gl.finish();
            self.give_back(gl);
            for kept in self.kept.drain(..) {
                gl.delete_texture(kept.texture);
                (self.egl.destroy_image)(self.display, kept.image);
            }
        }
    }

    /// Binds what draws the picture that is shown, if one is.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn bind(&self, gl: &glow::Context) -> Option<&PictureProgram> {
        let (picture, texture) = self.shown.as_ref()?;
        let (x, y) = picture.corner;
        if picture.rgba {
            let driver = self.driver.as_ref()?;
            // SAFETY: the caller sees to it, and everything used was made with this context.
            unsafe {
                gl.bind_texture(TEXTURE_EXTERNAL, Some(*texture));
                gl.use_program(Some(driver.program.program));
                gl.uniform_2_i32(driver.corner.as_ref(), x as i32, y as i32);
            }
            return Some(&driver.program);
        }
        if let Some(yuv) = &self.yuv {
            // SAFETY: the caller sees to it, and everything used was made with this context.
            unsafe {
                gl.bind_texture(TEXTURE_EXTERNAL, Some(*texture));
                gl.use_program(Some(yuv.program.program));
                gl.uniform_2_i32(yuv.corner.as_ref(), x as i32, y as i32);
                gl.uniform_1_i32(yuv.full.as_ref(), picture.full_range.into());
            }
            return Some(&yuv.program);
        }
        let driver = self.driver.as_ref()?;
        // SAFETY: the caller sees to it, and everything used was made with this context.
        unsafe {
            gl.bind_texture(TEXTURE_EXTERNAL, Some(*texture));
            gl.use_program(Some(driver.program.program));
            gl.uniform_2_i32(driver.corner.as_ref(), x as i32, y as i32);
        }
        Some(&driver.program)
    }

    /// Gives back and deletes all that it has.
    ///
    /// # Safety
    /// The context has to be current.
    pub(super) unsafe fn delete(mut self, gl: &glow::Context) {
        // SAFETY: the caller sees to it.
        unsafe {
            self.give_back(gl);
            for kept in self.kept.drain(..) {
                gl.delete_texture(kept.texture);
                (self.egl.destroy_image)(self.display, kept.image);
            }
            if let Some(yuv) = self.yuv.take() {
                gl.delete_program(yuv.program.program);
            }
            if let Some(driver) = self.driver.take() {
                gl.delete_program(driver.program.program);
            }
        }
    }
}
