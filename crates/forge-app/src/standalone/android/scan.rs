//! **Reads QR codes** for the camera's screen (`tools/android/ScanActivity.java`), with the feature
//! `scan`.

use std::sync::atomic::{AtomicUsize, Ordering};

use jni::JNIEnv;
use jni::objects::{JByteBuffer, JClass};
use jni::sys::{jint, jstring};

/// How far each picture is turned before it is looked at, in radians: the library finds codes that
/// stand nearly straight, and a code looks the same for it after each quarter turn.
const TURNS: [f32; 4] = [0.0, 0.39, 0.785, 1.18];

/// Which of them is next: the camera gives many pictures.
static LOOKED: AtomicUsize = AtomicUsize::new(0);

/// The text of the first QR code in a picture, of which `at` gives the brightness.
fn read((w, h): (usize, usize), turn: f32, at: impl Fn(usize, usize) -> u8) -> Option<String> {
    let (sin, cos) = turn.sin_cos();
    let (mx, my) = (w as f32 / 2.0, h as f32 / 2.0);
    let turned = |x: usize, y: usize| {
        let (x, y) = (x as f32 - mx, y as f32 - my);
        let (x, y) = (x * cos - y * sin + mx, x * sin + y * cos + my);
        // What is beside the picture is as its edge.
        at((x.max(0.0) as usize).min(w - 1), (y.max(0.0) as usize).min(h - 1))
    };
    let mut picture = rqrr::PreparedImage::prepare_from_greyscale(w, h, turned);
    picture.detect_grids().iter().find_map(|code| code.decode().ok()).map(|(_, text)| text)
}

/// `ScanActivity.decode`.
#[allow(unsafe_code, reason = "Java finds it by this name, and lends it the camera's picture")]
#[unsafe(no_mangle)]
extern "system" fn Java_org_emuforge_app_ScanActivity_decode(
    env: JNIEnv<'_>,
    _class: JClass<'_>,
    pixels: JByteBuffer<'_>,
    width: jint,
    height: jint,
    stride: jint,
) -> jstring {
    let none = std::ptr::null_mut();
    let sizes = [width, height, stride].map(|size| usize::try_from(size).unwrap_or(0));
    let [width, height, stride] = sizes;
    let (Ok(start), Ok(len)) =
        (env.get_direct_buffer_address(&pixels), env.get_direct_buffer_capacity(&pixels))
    else {
        return none;
    };
    if width == 0 || height == 0 || stride < width || len < stride * (height - 1) + width {
        return none;
    }
    // SAFETY: the buffer is the picture's, which Java keeps open until this returns.
    let pixels = unsafe { std::slice::from_raw_parts(start, len) };
    let turn = TURNS[LOOKED.fetch_add(1, Ordering::Relaxed) % TURNS.len()];
    read((width, height), turn, |x, y| pixels[y * stride + x])
        .and_then(|text| env.new_string(text).ok())
        .map_or(none, |text| text.into_raw())
}
