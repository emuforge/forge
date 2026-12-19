//! **How a game's picture is scaled to a window**, for OpenGL and for a page's WebGL: the shader, which
//! keeps its dots sharp at any size, and where the picture is. Metal's is the same
//! (`video_metal.rs`).

use crate::place::{place, place_integer};

/// Covers the whole viewport. It needs no vertices.
pub(crate) const VERTEX: &str = "
out vec2 at;
void main() {
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    at = vec2(corner.x, 1.0 - corner.y);
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}";

/// Draws the picture into `place` (its left and bottom edges in the window, and its size): each
/// pixel is the average of the dots under it, weighed by how much of the pixel each covers.
/// `fetch` gives a dot, counted from the top left; what comes before this defines it.
pub(crate) const PICTURE: &str = "
out vec4 color;
uniform ivec2 size;
uniform vec4 place;
// At most this many dots across a pixel, in each direction: a picture up to five times as
// large as its place.
const int MOST = 6;
void main() {
    vec2 dots = vec2(size);
    vec2 per_pixel = dots / place.zw;
    vec2 centre = vec2(gl_FragCoord.x - place.x, place.y + place.w - gl_FragCoord.y) * per_pixel;
    vec2 low = centre - 0.5 * per_pixel;
    vec2 high = centre + 0.5 * per_pixel;
    ivec2 first = ivec2(floor(low));
    ivec2 last = min(ivec2(floor(high)), first + (MOST - 1));
    if (first == last) {
        color = vec4(fetch(clamp(first, ivec2(0), size - 1)).rgb, 1.0);
        return;
    }
    vec3 sum = vec3(0.0);
    float total = 0.0;
    for (int y = first.y; y <= last.y; y++) {
        float cover_y = min(high.y, float(y + 1)) - max(low.y, float(y));
        if (cover_y <= 0.0) continue;
        for (int x = first.x; x <= last.x; x++) {
            float weight = (min(high.x, float(x + 1)) - max(low.x, float(x))) * cover_y;
            if (weight <= 0.0) continue;
            sum += weight * fetch(clamp(ivec2(x, y), ivec2(0), size - 1)).rgb;
            total += weight;
        }
    }
    color = vec4(sum / max(total, 1e-6), 1.0);
}";

/// Dots from a texture.
pub(crate) const FROM_TEXTURE: &str = "
uniform sampler2D image;
vec4 fetch(ivec2 at) { return texelFetch(image, at, 0); }";

/// The vertex and the fragment shader for OpenGL ES 3, which WebGL 2 is. Four vertices without data
/// are a strip over the viewport, which is the picture's place. Its uniforms are `image`, `size` and
/// `place`.
#[must_use]
pub fn shaders() -> [String; 2] {
    let es = "#version 300 es\nprecision highp float;\nprecision highp int;\n";
    [format!("{es}{VERTEX}"), format!("{es}{FROM_TEXTURE}{PICTURE}")]
}

/// Where a picture of `size` is in a window: its left and bottom edges, and its size. `shape` is its
/// width for its height, or nothing for the window's. With `integer`, its lines are a whole number
/// of pixels high.
#[must_use]
pub fn place_of(
    window: (u32, u32),
    size: (u32, u32),
    shape: Option<f64>,
    integer: bool,
) -> [i32; 4] {
    if integer {
        place_integer(window.0, window.1, shape, size)
    } else {
        place(window.0, window.1, shape)
    }
}
