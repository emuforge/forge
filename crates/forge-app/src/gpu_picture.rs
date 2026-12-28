//! **Shows a Vulkan renderer's pictures from where they are,** on Android and macOS
//! ([`forge_gpu_picture`]): in a core's own app, and through `forge-c` in a front end.

#[cfg(target_os = "macos")]
use std::collections::VecDeque;

pub use forge_gpu_picture::Frame;

use crate::screen::Screen;

/// The pictures that a console shows. It lives as long as the console.
#[derive(Debug, Default)]
pub struct GpuPictures {
    /// Shown, or waiting to be, oldest first.
    #[cfg(target_os = "macos")]
    in_flight: VecDeque<Frame>,
    failed: bool,
}

impl GpuPictures {
    /// Whether to make such pictures for this screen. When it is `false`, give it pixels.
    #[must_use]
    pub fn wanted(&self, screen: &Screen<'_>) -> bool {
        #[cfg(target_os = "macos")]
        let takes = screen.accepts_iosurface();
        // What a host cannot show is only known from the first picture.
        #[cfg(target_os = "android")]
        let takes = screen.has_window() || screen.awaits_window();
        takes && !self.failed
    }

    /// Shows a picture until the next one. While Android's window is still to come it is dropped,
    /// which gives it back to its ring.
    ///
    /// # Errors
    /// The screen cannot show such pictures, and [`Self::wanted`] is `false` from now on.
    pub fn show(&mut self, screen: &mut Screen<'_>, frame: Frame) -> Result<(), String> {
        let shown = self.try_show(screen, frame);
        if shown.is_err() {
            self.give_up(screen);
        }
        shown
    }

    /// The renderer could not make one: [`Self::wanted`] is `false` from now on.
    pub fn give_up(&mut self, screen: &mut Screen<'_>) {
        self.failed = true;
        self.clear(screen);
    }

    #[cfg(target_os = "android")]
    #[expect(unsafe_code, reason = "a frame holds a reference of its buffer")]
    #[expect(clippy::unused_self, reason = "macOS keeps the frames in it")]
    fn try_show(&mut self, screen: &mut Screen<'_>, mut frame: Frame) -> Result<(), String> {
        if screen.awaits_window() {
            return Ok(());
        }
        let buffer = std::ptr::NonNull::new(frame.handle).ok_or("a picture has no buffer")?;
        let (size, ready) = (frame.size, frame.ready.take());
        let give_back = Box::new(move |released| {
            frame.released = released;
            drop(frame);
        });
        // SAFETY: the frame holds the buffer, and `give_back` holds the frame.
        let picture = unsafe {
            crate::screen::HardwarePicture::rgba_from_raw(buffer, size, ready, give_back)
        };
        screen.hardware(picture)
    }

    #[cfg(target_os = "macos")]
    fn try_show(&mut self, screen: &mut Screen<'_>, frame: Frame) -> Result<(), String> {
        /// One is shown, and one waits for the display.
        const HELD: usize = 2;
        let picture = crate::screen::IosurfacePicture {
            iosurface: frame.handle,
            iosurface_id: frame.surface_id,
            size: frame.size,
            bytes_per_row: frame.stride,
            pixel_format: crate::screen::IOSURFACE_FORMAT_RGBA8,
        };
        if !screen.accepts_iosurface_ring() {
            return screen.iosurface(picture);
        }
        screen.iosurface_push(u64::from(frame.id), picture)?;
        self.in_flight.push_back(frame);
        while self.in_flight.len() > HELD {
            if let Some(old) = self.in_flight.pop_front() {
                screen.iosurface_wait(u64::from(old.id));
            }
        }
        Ok(())
    }

    /// Gives every picture back, such as when the renderer changes.
    pub fn clear(&mut self, screen: &mut Screen<'_>) {
        #[cfg(target_os = "macos")]
        if !self.in_flight.is_empty() {
            screen.iosurface_wait(0);
            self.in_flight.clear();
        }
        #[cfg(target_os = "android")]
        let _ = screen;
    }
}
