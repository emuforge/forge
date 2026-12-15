//! **Instanced OpenGL / OpenGL ES 2D UI renderer** executing [`crate::ui_gpu::UiFrame`] directly
//! on the GPU inside [`crate::video::Video`].
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::mem::{offset_of, size_of};

use glow::HasContext;

use crate::ui_gpu::{GpuInstance, UiCmd, UiFrame, UiTextureFormat, UiTextureUpload, pack_cmd};

const UI_VERT: &str = "
layout(location = 0) in vec4 i_rect;
layout(location = 1) in vec4 i_uv;
layout(location = 2) in vec4 i_color0;
layout(location = 3) in vec4 i_color1;
layout(location = 4) in vec4 i_params;

uniform vec2 u_viewport;

out vec2 v_pos;
out vec2 v_local;
out vec2 v_t;
flat out vec4 v_rect;
flat out vec4 v_uv;
flat out vec4 v_color0;
flat out vec4 v_color1;
flat out vec4 v_params;

void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    vec2 local = corner * i_rect.zw;
    vec2 pos = i_rect.xy + local;
    vec2 ndc = vec2(pos.x / u_viewport.x * 2.0 - 1.0, 1.0 - pos.y / u_viewport.y * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
    v_pos = pos;
    v_local = local;
    v_t = corner;
    v_rect = i_rect;
    v_uv = i_uv;
    v_color0 = i_color0;
    v_color1 = i_color1;
    v_params = i_params;
}
";

const UI_FRAG: &str = "
in vec2 v_pos;
in vec2 v_local;
in vec2 v_t;
flat in vec4 v_rect;
flat in vec4 v_uv;
flat in vec4 v_color0;
flat in vec4 v_color1;
flat in vec4 v_params;

uniform sampler2D u_tex;

out vec4 o_color;

float rounded_sdf(vec2 p, vec2 half_sz, float radius) {
    float r = min(radius, min(half_sz.x, half_sz.y));
    vec2 q = abs(p) - (half_sz - vec2(r));
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    int kind = int(v_params.w + 0.5);
    if (kind == 0) {
        // Rounded / chamfered filled or outlined rectangle with optional gradient/fade.
        vec2 half_sz = v_rect.zw * 0.5;
        vec2 p = v_local - half_sz;
        float radius = v_params.x;
        float stroke = v_params.y;
        float chamfer = v_params.z;
        float d;
        if (chamfer > 0.5) {
            float c = min(chamfer, min(half_sz.x, half_sz.y) * 0.9);
            float d_box = max(abs(p.x) - half_sz.x, abs(p.y) - half_sz.y);
            float d_diag = (abs(p.x) + abs(p.y) - (half_sz.x + half_sz.y - c)) * 0.70710678;
            d = max(d_box, d_diag);
        } else if (radius > 0.5) {
            d = rounded_sdf(p, half_sz, radius);
        } else {
            d = max(abs(p.x) - half_sz.x, abs(p.y) - half_sz.y);
        }
        float cov = clamp(0.5 - d, 0.0, 1.0);
        if (stroke > 0.0) {
            float inner = clamp(0.5 - (d + stroke), 0.0, 1.0);
            cov = max(cov - inner, 0.0);
        }
        if (cov <= 0.001) discard;
        int grad = int(v_uv.x + 0.5);
        vec4 col = v_color0;
        if (grad == 1) {
            col = mix(v_color0, v_color1, clamp(v_t.y, 0.0, 1.0));
        } else if (grad == 2) {
            col = mix(v_color0, v_color1, clamp(v_t.x, 0.0, 1.0));
        } else if (grad == 3) {
            col = mix(v_color0, v_color1, smoothstep(0.0, 1.0, clamp(v_t.y, 0.0, 1.0)));
        } else if (grad == 4) {
            col = mix(v_color0, v_color1, smoothstep(0.0, 1.0, clamp(v_t.x, 0.0, 1.0)));
        }
        o_color = vec4(col.rgb, col.a * cov);
    } else if (kind == 1) {
        // Radial spotlight glow.
        vec2 n = v_t * 2.0 - 1.0;
        float d2 = dot(n, n);
        if (d2 >= 1.0) discard;
        float inv = 1.0 - d2;
        o_color = vec4(v_color0.rgb, v_color0.a * inv * inv);
    } else if (kind == 2) {
        // Soft SDF drop shadow.
        vec2 p = v_pos - v_uv.xy;
        vec2 half_sz = v_uv.zw;
        float d = rounded_sdf(p, half_sz, v_params.x);
        float spread = max(v_params.y, 1.0);
        float t = clamp(1.0 - max(d, 0.0) / spread, 0.0, 1.0);
        float a = v_color0.a * t * t * 0.68;
        if (a <= 0.002) discard;
        o_color = vec4(v_color0.rgb, a);
    } else if (kind == 3) {
        // Procedural technical dot grid.
        float sp = max(v_params.x, 4.0);
        vec2 m = mod(floor(v_pos), sp);
        if (m.x >= 1.0 || m.y >= 1.0) discard;
        o_color = v_color0;
    } else if (kind == 4) {
        // Textured RGBA image with optional rounded-corner clip and per-edge alpha feathering.
        vec2 uv = mix(v_uv.xy, v_uv.zw, v_t);
        vec4 s = texture(u_tex, uv);
        float cov = 1.0;
        if (v_params.x > 0.5) {
            vec2 half_sz = v_rect.zw * 0.5;
            float d = rounded_sdf(v_local - half_sz, half_sz, v_params.x);
            cov = clamp(0.5 - d, 0.0, 1.0);
        }
        if (v_color1.x > 0.001) cov *= smoothstep(0.0, v_color1.x, v_t.x);
        if (v_color1.y > 0.001) cov *= smoothstep(0.0, v_color1.y, 1.0 - v_t.x);
        if (v_color1.z > 0.001) cov *= smoothstep(0.0, v_color1.z, v_t.y);
        if (v_color1.w > 0.001) cov *= smoothstep(0.0, v_color1.w, 1.0 - v_t.y);
        if (cov <= 0.001) discard;
        o_color = vec4(s.rgb * v_color0.rgb, s.a * v_color0.a * cov);
    } else {
        // Single-channel R8 font glyph atlas mask.
        vec2 uv = mix(v_uv.xy, v_uv.zw, v_t);
        float mask = texture(u_tex, uv).r;
        if (mask <= 0.002) discard;
        o_color = vec4(v_color0.rgb, v_color0.a * mask);
    }
}
";

struct UiTex {
    handle: glow::Texture,
    format: UiTextureFormat,
}

#[derive(Clone, Copy)]
struct DrawBatch {
    start: i32,
    count: i32,
    tex_id: Option<u64>,
    clip: Option<[i32; 4]>,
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
    instances: Vec<GpuInstance>,
    batches: Vec<DrawBatch>,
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
                instances: Vec::with_capacity(512),
                batches: Vec::with_capacity(64),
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

            // 3. Batch commands by `(clip, tex_id)` into contiguous instance ranges.
            // Untextured primitives (`tex_id == None`: rects, outlines, shadows, glows, dot grids)
            // never sample `u_tex`, so they merge seamlessly into an adjacent textured batch with
            // the same clip, collapsing interleaved widget shapes and glyph runs into one draw.
            self.instances.clear();
            self.batches.clear();
            let mut cur_clip: Option<[i32; 4]> = None;
            for &cmd in &frame.commands {
                match cmd {
                    UiCmd::Clip(c) => cur_clip = Some(c),
                    UiCmd::Unclip => cur_clip = None,
                    other => {
                        let Some((inst, tex_id)) = pack_cmd(other) else { continue };
                        let idx = self.instances.len() as i32;
                        self.instances.push(inst);
                        if let Some(last) = self.batches.last_mut()
                            && last.clip == cur_clip
                            && (tex_id.is_none() || last.tex_id.is_none() || last.tex_id == tex_id)
                        {
                            if last.tex_id.is_none() {
                                last.tex_id = tex_id;
                            }
                            last.count += 1;
                        } else {
                            self.batches.push(DrawBatch {
                                start: idx,
                                count: 1,
                                tex_id,
                                clip: cur_clip,
                            });
                        }
                    }
                }
            }

            // 4. Upload instance buffer once and render all batches.
            gl.viewport(0, 0, vp.0 as i32, vp.1 as i32);
            gl.disable(glow::SCISSOR_TEST);
            if clear {
                gl.clear_color(
                    f32::from(frame.clear[0]) / 255.0,
                    f32::from(frame.clear[1]) / 255.0,
                    f32::from(frame.clear[2]) / 255.0,
                    1.0,
                );
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            if self.instances.is_empty() {
                return;
            }

            let byte_len = std::mem::size_of_val(self.instances.as_slice());
            let bytes = std::slice::from_raw_parts(self.instances.as_ptr().cast::<u8>(), byte_len);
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
            gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ZERO,
                glow::ONE,
            );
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
            for batch in &self.batches {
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
