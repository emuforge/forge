//! **Instanced OpenGL / OpenGL ES 2D UI renderer** executing [`crate::ui_gpu::UiFrame`] directly
//! on the GPU inside [`crate::video::Video`].
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::mem::{offset_of, size_of};

use glow::HasContext;

use crate::ui_gpu::{
    GpuInstance, UI_FRAG, UI_VERT, UiBatches, UiFrame, UiTextureFormat, UiTextureUpload,
};

struct UiTex {
    handle: glow::Texture,
    format: UiTextureFormat,
}

/// GPU 2D UI pipeline and VRAM texture cache bound to an active OpenGL / GLES context.
pub(crate) struct UiGl {
    program: glow::Program,
    viewport_loc: Option<glow::UniformLocation>,
    tex_loc: Option<glow::UniformLocation>,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    vbo_cap: usize,
    textures: HashMap<u64, UiTex>,
    batches: UiBatches,
}

impl UiGl {
    /// Compiles the instanced 2D UI shader and creates its VAO/VBO on the current GL context.
    ///
    /// # Safety
    /// The OpenGL context `gl` must be current on the calling thread.
    pub(crate) unsafe fn new(gl: &glow::Context, preamble: &str) -> Result<Self, String> {
        // SAFETY: caller guarantees `gl` is current.
        unsafe {
            let program = gl.create_program()?;
            for (kind, src) in [(glow::VERTEX_SHADER, UI_VERT), (glow::FRAGMENT_SHADER, UI_FRAG)] {
                let sh = gl.create_shader(kind)?;
                gl.shader_source(sh, &format!("{preamble}{src}"));
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) {
                    let log = gl.get_shader_info_log(sh);
                    gl.delete_shader(sh);
                    gl.delete_program(program);
                    return Err(log);
                }
                gl.attach_shader(program, sh);
                gl.delete_shader(sh);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                let log = gl.get_program_info_log(program);
                gl.delete_program(program);
                return Err(log);
            }
            let viewport_loc = gl.get_uniform_location(program, "u_viewport");
            let tex_loc = gl.get_uniform_location(program, "u_tex");
            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let stride = size_of::<GpuInstance>() as i32;
            let attribs = [
                (0u32, offset_of!(GpuInstance, rect)),
                (1u32, offset_of!(GpuInstance, uv)),
                (2u32, offset_of!(GpuInstance, color0)),
                (3u32, offset_of!(GpuInstance, color1)),
                (4u32, offset_of!(GpuInstance, params)),
            ];
            for (loc, off) in attribs {
                gl.enable_vertex_attrib_array(loc);
                gl.vertex_attrib_pointer_f32(loc, 4, glow::FLOAT, false, stride, off as i32);
                gl.vertex_attrib_divisor(loc, 1);
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
            Ok(Self {
                program,
                viewport_loc,
                tex_loc,
                vao,
                vbo,
                vbo_cap: 0,
                textures: HashMap::new(),
                batches: UiBatches::default(),
            })
        }
    }

    /// Applies queued texture releases and uploads, then executes all batched UI draw commands.
    /// When `clear` is `false`, composites directly over the existing framebuffer contents (used
    /// for GPU-accelerated in-game pause menus).
    ///
    /// # Safety
    /// The OpenGL context `gl` must be current on the calling thread.
    pub(crate) unsafe fn draw(
        &mut self,
        gl: &glow::Context,
        frame: &UiFrame,
        vp: (u32, u32),
        clear: bool,
    ) {
        if vp.0 == 0 || vp.1 == 0 {
            return;
        }
        // SAFETY: caller guarantees `gl` is current.
        unsafe {
            // 1. Free evicted textures from VRAM.
            for id in &frame.releases {
                if let Some(tex) = self.textures.remove(id) {
                    gl.delete_texture(tex.handle);
                }
            }

            // 2. Apply queued full and sub-rect texture uploads.
            gl.active_texture(glow::TEXTURE0);
            for upload in &frame.uploads {
                match upload {
                    UiTextureUpload::Full { id, width, height, format, pixels } => {
                        if *width == 0 || *height == 0 {
                            continue;
                        }
                        let handle = match self.textures.get(id) {
                            Some(t) => t.handle,
                            None => match gl.create_texture() {
                                Ok(t) => {
                                    self.textures.insert(*id, UiTex { handle: t, format: *format });
                                    t
                                }
                                Err(_) => continue,
                            },
                        };
                        if let Some(slot) = self.textures.get_mut(id) {
                            slot.format = *format;
                        }
                        gl.bind_texture(glow::TEXTURE_2D, Some(handle));
                        gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_WRAP_S,
                            glow::CLAMP_TO_EDGE as i32,
                        );
                        gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_WRAP_T,
                            glow::CLAMP_TO_EDGE as i32,
                        );
                        gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MAG_FILTER,
                            glow::LINEAR as i32,
                        );
                        match format {
                            UiTextureFormat::Rgba8 => {
                                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                                gl.tex_image_2d(
                                    glow::TEXTURE_2D,
                                    0,
                                    glow::RGBA8 as i32,
                                    *width as i32,
                                    *height as i32,
                                    0,
                                    glow::RGBA,
                                    glow::UNSIGNED_BYTE,
                                    glow::PixelUnpackData::Slice(Some(pixels)),
                                );
                                // Hardware mipmaps keep downscaled cover art crisp with zero CPU work.
                                if *width >= 4 && *height >= 4 {
                                    gl.generate_mipmap(glow::TEXTURE_2D);
                                    gl.tex_parameter_i32(
                                        glow::TEXTURE_2D,
                                        glow::TEXTURE_MIN_FILTER,
                                        glow::LINEAR_MIPMAP_LINEAR as i32,
                                    );
                                } else {
                                    gl.tex_parameter_i32(
                                        glow::TEXTURE_2D,
                                        glow::TEXTURE_MIN_FILTER,
                                        glow::LINEAR as i32,
                                    );
                                }
                            }
                            UiTextureFormat::Alpha8 => {
                                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                                gl.tex_image_2d(
                                    glow::TEXTURE_2D,
                                    0,
                                    glow::R8 as i32,
                                    *width as i32,
                                    *height as i32,
                                    0,
                                    glow::RED,
                                    glow::UNSIGNED_BYTE,
                                    glow::PixelUnpackData::Slice(Some(pixels)),
                                );
                                gl.tex_parameter_i32(
                                    glow::TEXTURE_2D,
                                    glow::TEXTURE_MIN_FILTER,
                                    glow::LINEAR as i32,
                                );
                                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                            }
                        }
                    }
                    UiTextureUpload::SubRect { id, x, y, width, height, format, pixels } => {
                        if *width == 0 || *height == 0 {
                            continue;
                        }
                        let Some(tex) = self.textures.get(id) else { continue };
                        gl.bind_texture(glow::TEXTURE_2D, Some(tex.handle));
                        match format {
                            UiTextureFormat::Rgba8 => {
                                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                                gl.tex_sub_image_2d(
                                    glow::TEXTURE_2D,
                                    0,
                                    *x as i32,
                                    *y as i32,
                                    *width as i32,
                                    *height as i32,
                                    glow::RGBA,
                                    glow::UNSIGNED_BYTE,
                                    glow::PixelUnpackData::Slice(Some(pixels)),
                                );
                            }
                            UiTextureFormat::Alpha8 => {
                                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                                gl.tex_sub_image_2d(
                                    glow::TEXTURE_2D,
                                    0,
                                    *x as i32,
                                    *y as i32,
                                    *width as i32,
                                    *height as i32,
                                    glow::RED,
                                    glow::UNSIGNED_BYTE,
                                    glow::PixelUnpackData::Slice(Some(pixels)),
                                );
                                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                            }
                        }
                    }
                }
            }

            // 3. Batch the commands.
            self.batches.fill(frame);

            // 4. Upload instance buffer once and render all batches.
            gl.viewport(0, 0, vp.0 as i32, vp.1 as i32);
            gl.disable(glow::SCISSOR_TEST);
            if clear {
                gl.clear_color(
                    f32::from(frame.clear[0]) / 255.0,
                    f32::from(frame.clear[1]) / 255.0,
                    f32::from(frame.clear[2]) / 255.0,
                    f32::from(frame.clear[3]) / 255.0,
                );
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            if self.batches.instances.is_empty() {
                return;
            }

            let instances = self.batches.instances.as_slice();
            let byte_len = std::mem::size_of_val(instances);
            let bytes = std::slice::from_raw_parts(instances.as_ptr().cast::<u8>(), byte_len);
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            if byte_len > self.vbo_cap {
                let next_cap = byte_len.next_power_of_two().max(16 * 1024);
                gl.buffer_data_size(glow::ARRAY_BUFFER, next_cap as i32, glow::STREAM_DRAW);
                self.vbo_cap = next_cap;
            } else {
                // Orphan the buffer so the driver never stalls waiting on the previous frame.
                gl.buffer_data_size(glow::ARRAY_BUFFER, self.vbo_cap as i32, glow::STREAM_DRAW);
            }
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytes);

            gl.enable(glow::BLEND);
            // What is seen through keeps how much it covers, with colours multiplied by it. The
            // window's own alpha stays as it is.
            let (keeps, covers) = if clear && frame.clear[3] < 255 {
                (glow::ONE_MINUS_SRC_ALPHA, glow::ONE)
            } else {
                (glow::ONE, glow::ZERO)
            };
            gl.blend_func_separate(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA, covers, keeps);
            gl.use_program(Some(self.program));
            gl.uniform_2_f32(self.viewport_loc.as_ref(), vp.0 as f32, vp.1 as f32);
            gl.uniform_1_i32(self.tex_loc.as_ref(), 0);

            let stride = size_of::<GpuInstance>() as i32;
            let attribs = [
                (0u32, offset_of!(GpuInstance, rect)),
                (1u32, offset_of!(GpuInstance, uv)),
                (2u32, offset_of!(GpuInstance, color0)),
                (3u32, offset_of!(GpuInstance, color1)),
                (4u32, offset_of!(GpuInstance, params)),
            ];
            let mut active_clip: Option<[i32; 4]> = None;
            let mut active_tex: Option<u64> = None;
            for batch in &self.batches.batches {
                if batch.clip != active_clip {
                    active_clip = batch.clip;
                    if let Some([cx, cy, cw, ch]) = active_clip {
                        let gl_y = vp.1 as i32 - (cy + ch);
                        gl.enable(glow::SCISSOR_TEST);
                        gl.scissor(cx, gl_y, cw.max(0), ch.max(0));
                    } else {
                        gl.disable(glow::SCISSOR_TEST);
                    }
                }
                if let Some(tid) = batch.tex_id
                    && active_tex != Some(tid)
                {
                    if let Some(tex) = self.textures.get(&tid) {
                        gl.bind_texture(glow::TEXTURE_2D, Some(tex.handle));
                        active_tex = Some(tid);
                    } else {
                        continue;
                    }
                }
                let base_byte = batch.start as usize * size_of::<GpuInstance>();
                for (loc, off) in attribs {
                    gl.vertex_attrib_pointer_f32(
                        loc,
                        4,
                        glow::FLOAT,
                        false,
                        stride,
                        (base_byte + off) as i32,
                    );
                }
                gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, batch.count);
            }
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
    }

    /// Deletes all GL objects owned by this UI renderer.
    ///
    /// # Safety
    /// The OpenGL context `gl` must be current on the calling thread.
    pub(crate) unsafe fn destroy(&mut self, gl: &glow::Context) {
        // SAFETY: caller guarantees `gl` is current.
        unsafe {
            for (_, tex) in self.textures.drain() {
                gl.delete_texture(tex.handle);
            }
            gl.delete_buffer(self.vbo);
            gl.delete_vertex_array(self.vao);
            gl.delete_program(self.program);
        }
    }
}
