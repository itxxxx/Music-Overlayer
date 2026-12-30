//! Draws a turned texture with four looks into it for each pixel of the screen. egui looks once,
//! and turned, that look lands between the texture's pixels by a different amount at each pixel of
//! the screen: thin lines come out beaded, and glitter as they turn. The textures drawn here are
//! twice as fine as the screen, and four looks a quarter of a pixel from the middle see all of the
//! pixel, whichever way it's turned.

use std::sync::{Arc, Mutex};

use eframe::egui::{self, Painter, Rect, TextureId, epaint::Vertex};
use eframe::egui_glow::{CallbackFn, ShaderVersion};
use eframe::glow::{self, HasContext};

const VERTEX: &str = "
#if NEW_SHADER_INTERFACE
    #define I in
    #define O out
#else
    #define I attribute
    #define O varying
#endif
uniform vec2 u_screen_size;
I vec2 a_pos;
I vec2 a_tc;
I vec4 a_rgba;
O vec2 v_tc;
O vec4 v_rgba;
void main() {
    gl_Position = vec4(2.0 * a_pos.x / u_screen_size.x - 1.0, 1.0 - 2.0 * a_pos.y / u_screen_size.y, 0.0, 1.0);
    v_tc = a_tc;
    v_rgba = a_rgba;
}
";

const FRAGMENT: &str = "
#ifdef GL_ES
    precision highp float;
#endif
uniform sampler2D u_sampler;
#if NEW_SHADER_INTERFACE
    in vec2 v_tc;
    in vec4 v_rgba;
    out vec4 f_color;
    #define gl_FragColor f_color
    #define texture2D texture
#else
    varying vec2 v_tc;
    varying vec4 v_rgba;
#endif
// The texture's own pixels (its half-size copy would be the one look egui takes).
vec4 at(vec2 tc) {
    return texture2D(u_sampler, tc, -1.0);
}
void main() {
    vec2 x = dFdx(v_tc) * 0.25;
    vec2 y = dFdy(v_tc) * 0.25;
    // Multiplied as egui does, in gamma space.
    gl_FragColor = v_rgba * 0.25 * (at(v_tc - x - y) + at(v_tc + x - y) + at(v_tc - x + y) + at(v_tc + x + y));
}
";

struct Program {
    program: glow::Program,
    vertices: glow::VertexArray,
    buffer: glow::Buffer,
    screen: glow::UniformLocation,
    sampler: glow::UniformLocation,
}

/// Made on the GPU the first time it draws: None until then, Some(None) if the GPU wouldn't.
#[derive(Clone, Default)]
pub struct Turner(Arc<Mutex<Option<Option<Program>>>>);

impl Turner {
    /// False once the GPU turned it down: egui's own drawing is better than none.
    pub fn works(&self) -> bool {
        !matches!(*self.0.lock().unwrap(), Some(None))
    }

    /// A box of four corners, as egui would draw it from a mesh.
    pub fn draw(&self, p: &Painter, texture: TextureId, corners: [Vertex; 4]) {
        let turner = self.0.clone();
        let callback = CallbackFn::new(move |info, painter| {
            let Some(texture) = painter.texture(texture) else { return };
            let gl = painter.gl();
            let mut made = turner.lock().unwrap();
            let Some(program) = made.get_or_insert_with(|| unsafe { make(gl) }) else { return };
            let ppp = info.pixels_per_point;
            let [width, height] = info.screen_size_px;
            let mut data = [0.0f32; 32];
            for (corner, Vertex { pos, uv, color }) in data.chunks_exact_mut(8).zip(corners) {
                let [r, g, b, a] = color.to_array().map(|c| f32::from(c) / 255.0);
                corner.copy_from_slice(&[pos.x * ppp, pos.y * ppp, uv.x, uv.y, r, g, b, a]);
            }
            // egui puts back what it uses afterwards; blending and clipping stay as it set them.
            unsafe {
                gl.viewport(0, 0, width as i32, height as i32);
                gl.use_program(Some(program.program));
                gl.uniform_2_f32(Some(&program.screen), width as f32, height as f32);
                gl.uniform_1_i32(Some(&program.sampler), 0);
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.bind_vertex_array(Some(program.vertices));
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(program.buffer));
                let bytes = std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), size_of_val(&data));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
                gl.draw_arrays(glow::TRIANGLE_FAN, 0, 4);
                gl.bind_vertex_array(None);
            }
        });
        let rect = Rect::from_points(&corners.map(|corner| corner.pos));
        p.add(egui::PaintCallback { rect, callback: Arc::new(callback) });
    }
}

unsafe fn make(gl: &glow::Context) -> Option<Program> {
    let version = ShaderVersion::get(gl);
    let header = format!("{}\n#define NEW_SHADER_INTERFACE {}\n", version.version_declaration(), i32::from(version.is_new_shader_interface()));
    unsafe {
        let program = gl.create_program().ok()?;
        for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
            let shader = gl.create_shader(kind).ok()?;
            gl.shader_source(shader, &format!("{header}{source}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                crate::log::log("logo", &format!("turning: {}", gl.get_shader_info_log(shader)));
                return None;
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            crate::log::log("logo", &format!("turning: {}", gl.get_program_info_log(program)));
            return None;
        }
        let vertices = gl.create_vertex_array().ok()?;
        let buffer = gl.create_buffer().ok()?;
        gl.bind_vertex_array(Some(vertices));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
        // Each corner: where (pixels), where in the texture, and its colour.
        for (name, size, offset) in [("a_pos", 2, 0), ("a_tc", 2, 2), ("a_rgba", 4, 4)] {
            let at = gl.get_attrib_location(program, name)?;
            gl.enable_vertex_attrib_array(at);
            gl.vertex_attrib_pointer_f32(at, size, glow::FLOAT, false, 32, offset * 4);
        }
        gl.bind_vertex_array(None);
        let screen = gl.get_uniform_location(program, "u_screen_size")?;
        let sampler = gl.get_uniform_location(program, "u_sampler")?;
        Some(Program { program, vertices, buffer, screen, sampler })
    }
}
