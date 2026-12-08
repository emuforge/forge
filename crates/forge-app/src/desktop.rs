//! **How the desktop knows the app**: its id, its icon and its desktop entry.
//!
//! An app says them once, when it starts ([`set`]). Its windows then have the id as their
//! Wayland app id and X11 class, and on X11 its icon. **Wayland has no icon of a window's own**
//! (winit 0.30 does not speak `xdg-toplevel-icon`): the desktop finds the icon by the app id, in
//! a desktop entry of that name. [`install`] writes one for the program that runs, with its icon,
//! in the player's own folders (`~/.local/share/applications` and `icons`), and the emulators'
//! `--install-desktop` calls it. A package that installs its own entry needs none.

#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// What the desktop knows an app by.
#[derive(Clone, Copy, Debug)]
pub struct App {
    /// Its id, in lower case: the name of its desktop entry and icon, such as `nesemu`.
    pub id: &'static str,
    /// Its icon: a PNG, 256 pixels square (`packaging/linux/<id>.png`).
    pub icon: Option<&'static [u8]>,
    /// Its desktop entry (`packaging/linux/<id>.desktop`). Its `Exec` is changed to the program
    /// that runs when it is installed.
    pub entry: Option<&'static str>,
}

static APP: OnceLock<App> = OnceLock::new();

/// **Says what the app is**, before its first window. Only the first call counts.
pub fn set(app: App) {
    let _ = APP.set(app);
}

/// What the app is, if it said.
pub fn app() -> Option<App> {
    APP.get().copied()
}

/// The icon as RGBA pixels, with its size.
#[cfg(not(target_family = "wasm"))]
pub fn icon_rgba() -> Option<(Vec<u8>, (u32, u32))> {
    decode_png(app()?.icon?)
}

/// A PNG's pixels, as RGBA, and its size.
#[cfg(not(target_family = "wasm"))]
pub fn decode_png(png: &[u8]) -> Option<(Vec<u8>, (u32, u32))> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => pixels,
        png::ColorType::Rgb => {
            pixels.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
        }
        png::ColorType::GrayscaleAlpha => {
            pixels.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        png::ColorType::Grayscale => pixels.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some((rgba, (info.width, info.height)))
}

/// **Installs the app's desktop entry and icon** for the program that runs (an AppImage's own
/// file when it is one), in the player's folders, and says what was written.
///
/// # Errors
/// The app said no entry or icon, there is no home folder, or a file cannot be written.
#[cfg(not(target_family = "wasm"))]
pub fn install() -> Result<Vec<PathBuf>, String> {
    let app = app().ok_or("the app did not say what it is")?;
    let (Some(icon), Some(entry)) = (app.icon, app.entry) else {
        return Err(format!("{} has no desktop entry or icon", app.id));
    };
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or("there is no home folder")?;
    // An AppImage runs from a folder that goes away: its entry starts the AppImage.
    let program = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .ok_or("cannot find this program")?;
    let entry = entry_for(entry, app.id, &program);
    let files = [
        (data.join(format!("applications/{}.desktop", app.id)), entry.into_bytes()),
        (data.join(format!("icons/hicolor/256x256/apps/{}.png", app.id)), icon.to_vec()),
    ];
    for (path, bytes) in &files {
        write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(files.into_iter().map(|(path, _)| path).collect())
}

#[cfg(not(target_family = "wasm"))]
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)
}

/// A desktop entry that starts `program`, and that the desktop matches to the app's windows.
#[cfg(not(target_family = "wasm"))]
fn entry_for(entry: &str, id: &str, program: &Path) -> String {
    let quoted = format!("\"{}\"", program.display().to_string().replace('"', "\\\""));
    let mut lines: Vec<String> = Vec::new();
    for line in entry.lines() {
        if let Some(rest) = line.strip_prefix("Exec=") {
            // The program's name is the first word: the rest are its arguments, such as `%f`.
            let arguments = rest.split_once(' ').map_or("", |(_, rest)| rest);
            lines.push(format!("Exec={quoted} {arguments}").trim_end().to_owned());
        } else if !line.starts_with("StartupWMClass=") && !line.starts_with("TryExec=") {
            lines.push(line.to_owned());
        }
    }
    lines.push(format!("StartupWMClass={id}"));
    lines.join("\n") + "\n"
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn an_entry_starts_this_program_and_names_its_windows() {
        let entry = "[Desktop Entry]\nType=Application\nName=nesemu\nExec=nesemu %f\nIcon=nesemu\n";
        let made = entry_for(entry, "nesemu", Path::new("/opt/my games/nesemu"));
        assert!(made.contains("Exec=\"/opt/my games/nesemu\" %f\n"));
        assert!(made.contains("Icon=nesemu\n"));
        assert!(made.ends_with("StartupWMClass=nesemu\n"));
    }

    #[test]
    fn a_png_is_read_as_rgba() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 1);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("a header");
            writer.write_image_data(&[1, 2, 3, 4, 5, 6]).expect("pixels");
        }
        let (rgba, size) = decode_png(&png).expect("a picture");
        assert_eq!(size, (2, 1));
        assert_eq!(rgba, [1, 2, 3, 255, 4, 5, 6, 255]);
    }
}
