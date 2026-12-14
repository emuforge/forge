//! **Where the picture and the menu are in a window,** whatever draws them: OpenGL
//! (`video.rs`) or Metal (`video_metal.rs`). A place's second number is its distance from the
//! bottom edge, as OpenGL counts. Metal counts from the top, and takes [`top`].

/// The menu's shape.
pub(crate) const MENU: f64 = 4.0 / 3.0;

/// A place in the window: its left and bottom edges, as OpenGL counts them, and its size.
pub(crate) type Place = [i32; 4];

/// Where something of this shape is in a window: in the middle, and as large as it can be.
/// Without a shape, it is all of the window.
pub(crate) fn place(width: u32, height: u32, shape: Option<f64>) -> Place {
    let (w, h) = (f64::from(width), f64::from(height));
    let (pw, ph) = match shape {
        Some(shape) if w / h > shape => (h * shape, h),
        Some(shape) => (w, w / shape),
        None => (w, h),
    };
    [(w - pw) / 2.0, (h - ph) / 2.0, pw, ph].map(|v| v.round() as i32)
}

/// Fits a picture inside a sub-rectangle `[bx, by, bw, bh]` (counted from top-left of a window
/// of `window_height`) and returns an OpenGL bottom-left [`Place`].
pub(crate) fn place_in_bounds(
    window_height: u32,
    bounds: [i32; 4],
    shape: Option<f64>,
    integer: bool,
    size: (u32, u32),
) -> Place {
    let bw = bounds[2].max(1) as u32;
    let bh = bounds[3].max(1) as u32;
    let [lx, ly, pw, ph] =
        if integer { place_integer(bw, bh, shape, size) } else { place(bw, bh, shape) };
    // Convert top-left sub-bounds into OpenGL bottom-left window coordinates.
    let top_y = bounds[1] + (bh as i32 - ly - ph);
    let bottom_y = window_height as i32 - top_y - ph;
    [bounds[0] + lx, bottom_y, pw, ph]
}

/// Where the picture is with integer scaling: as `place`, with its height the largest whole
/// multiple of the picture's lines that fits, so that every line is as many pixels high as the
/// others. Its width follows the shape, or is a whole multiple of the picture's width too when the
/// shape is the window's. A window that is smaller than the picture itself gets `place`.
pub(crate) fn place_integer(
    width: u32,
    height: u32,
    shape: Option<f64>,
    size: (u32, u32),
) -> Place {
    let fitted = place(width, height, shape);
    let [_, _, fit_w, fit_h] = fitted.map(|v| v.max(0).unsigned_abs());
    let (dots, lines) = size;
    if dots == 0 || lines == 0 || fit_h < lines {
        return fitted;
    }
    let ph = fit_h / lines * lines;
    let pw = match shape {
        Some(shape) => (f64::from(ph) * shape).round() as u32,
        None if fit_w >= dots => fit_w / dots * dots,
        None => fit_w,
    };
    let (w, h) = (i64::from(width), i64::from(height));
    let (pw, ph) = (i64::from(pw), i64::from(ph));
    [(w - pw) / 2, (h - ph) / 2, pw, ph].map(|v| v as i32)
}

/// Where the menu is: over the picture, so that it keeps its place and size, or in its own shape
/// where the picture is narrower, so that its letters are not squeezed.
pub(crate) fn place_overlay(width: u32, height: u32, shape: Option<f64>) -> Place {
    let shape = shape.map(|shape| shape.max(MENU));
    match shape {
        None if f64::from(width) < f64::from(height) * MENU => place(width, height, Some(MENU)),
        shape => place(width, height, shape),
    }
}

/// Which dot of a picture of this size is at a point of the window, counted from its top left
/// corner. It can be outside of the picture.
pub(crate) fn dot_at(place: Place, size: (u32, u32), (x, y): (f64, f64)) -> (i32, i32) {
    // The picture is in the middle, so it is as far from the top as from the bottom.
    let [left, top, w, h] = place.map(f64::from);
    let dot =
        |at: f64, length: f64, dots: u32| (at / length.max(1.0) * f64::from(dots)).floor() as i32;
    (dot(x - left, w, size.0), dot(y - top, h, size.1))
}

/// The bytes of a picture of this size.
pub(crate) fn bytes((width, height): (u32, u32)) -> usize {
    width as usize * height as usize * 4
}

/// The distance of a place from the top edge of a window this high, for what counts from the top
/// (Metal). It is the same place: the same pixels are covered.
#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) fn top(place: Place, height: u32) -> i32 {
    let [_, bottom, _, h] = place;
    height as i32 - bottom - h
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

    #[test]
    fn integer_scaling_makes_the_height_a_whole_multiple_of_the_lines() {
        // 240 lines in a window 1000 high: 4 times, 960. The width follows the shape.
        let [x, y, w, h] = place_integer(1920, 1000, Some(4.0 / 3.0), (256, 240));
        assert_eq!((w, h), (1280, 960));
        assert_eq!((x, y), ((1920 - 1280) / 2, 20));
    }

    #[test]
    fn integer_scaling_with_the_window_s_shape_makes_the_width_a_whole_multiple_too() {
        let [_, _, w, h] = place_integer(1000, 1000, None, (256, 240));
        assert_eq!((w, h), (768, 960));
    }

    #[test]
    fn a_place_from_the_top_covers_the_same_pixels_as_from_the_bottom() {
        // 1001 high with 750: 125.5 rounds to 126 below, and so 125 above.
        let place = place(1000, 1001, Some(MENU));
        assert_eq!(place, [0, 126, 1000, 750]);
        assert_eq!(top(place, 1001), 125);
        assert_eq!(top([0, 0, 10, 10], 10), 0);
    }

    #[test]
    fn integer_scaling_in_a_window_smaller_than_the_picture_fits_it_as_before() {
        assert_eq!(
            place_integer(200, 150, Some(4.0 / 3.0), (256, 240)),
            place(200, 150, Some(4.0 / 3.0))
        );
    }
}
