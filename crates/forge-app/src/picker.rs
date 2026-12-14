//! **A player who starts the app without a game picks one,** in the system's own window for
//! opening files, as the Android app does (`standalone/android.rs`). It is what happens when the
//! app is opened from the Finder, the Dock, Launchpad, a desktop launcher or without arguments.
//!
//! | System | How |
//! |---|---|
//! | macOS | `NSOpenPanel` |
//! | Linux / Unix | XDG Desktop Portal (`org.freedesktop.portal.FileChooser`) over D-Bus, falling back to `kdialog` or `zenity` |
//! | Windows | `GetOpenFileNameW` (`comdlg32.dll`) |
//! | Android | `ACTION_OPEN_DOCUMENT` (`standalone/android.rs`) |
//!
//! It runs in the event loop, once the system has finished starting the app, and before the
//! game's window opens. Shown before the event loop runs, the window made macOS finish starting
//! the app before winit listened: the app had no menu, and the game's window never came to the
//! front.

use std::path::PathBuf;

/// Whether this system has a window for picking a game.
pub(crate) const AVAILABLE: bool = cfg!(any(unix, windows));

/// Shows the window for picking a game for `emulator`, with files whose names end in one of
/// `kinds` (without the dot), and gives the one that was picked, or none if the player did not
/// pick one.
#[cfg(target_os = "macos")]
pub(crate) fn pick_game(emulator: &str, kinds: &[String]) -> Result<Option<PathBuf>, String> {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};
    use objc2_uniform_type_identifiers::UTType;

    let main = MainThreadMarker::new().ok_or("a game is picked on the main thread")?;
    // In front of what the player started the app from, such as the Finder.
    #[allow(deprecated, reason = "NSApplication's activate() needs macOS 14, and this runs on 12")]
    NSApplication::sharedApplication(main).activateIgnoringOtherApps(true);
    let panel = NSOpenPanel::openPanel(main);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setTitle(Some(&NSString::from_str(&format!("Open a game in {emulator}"))));
    panel.setMessage(Some(&NSString::from_str(&format!("Choose a game for {emulator}"))));
    let types: Vec<Retained<UTType>> = kinds
        .iter()
        .filter_map(|kind| UTType::typeWithFilenameExtension(&NSString::from_str(kind)))
        .collect();
    if !types.is_empty() {
        panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    }
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let path =
        panel.URL().and_then(|url| url.path()).ok_or("the game that was picked has no path")?;
    Ok(Some(PathBuf::from(path.to_string())))
}

/// Picks a game on iOS through an asynchronous `UIDocumentPickerViewController` (`ios` module).
/// Synchronous picking is not used on iOS because UIKit presents document pickers modally inside
/// the running event loop.
#[cfg(target_os = "ios")]
#[allow(dead_code)]
pub(crate) fn pick_game(_emulator: &str, _kinds: &[String]) -> Result<Option<PathBuf>, String> {
    Err("iOS picks games asynchronously through UIDocumentPickerViewController".into())
}

/// Picks a game on Linux and other Unix desktops: first through the XDG Desktop Portal over the
/// session D-Bus (zero C dependencies, works on Wayland, X11 and inside AppImages), falling back
/// to `kdialog` or `zenity` when no portal is available.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
pub(crate) fn pick_game(emulator: &str, kinds: &[String]) -> Result<Option<PathBuf>, String> {
    match unix::pick_portal(emulator, kinds) {
        Ok(picked) => Ok(picked),
        Err(why) => {
            log::debug!(target: "app", "file picker portal unavailable: {why}");
            if let Some(picked) = unix::pick_kdialog(emulator, kinds) {
                return Ok(picked);
            }
            if let Some(picked) = unix::pick_zenity(emulator, kinds) {
                return Ok(picked);
            }
            Err(format!("cannot open a file picker ({why}); pass a game on the command line"))
        }
    }
}

/// Picks a game on Windows through `GetOpenFileNameW` (`comdlg32.dll`).
#[cfg(windows)]
pub(crate) fn pick_game(emulator: &str, kinds: &[String]) -> Result<Option<PathBuf>, String> {
    windows::pick_game(emulator, kinds)
}

/// There is no window for picking a game on other systems ([`AVAILABLE`]).
#[cfg(not(any(unix, windows)))]
pub(crate) fn pick_game(_emulator: &str, _kinds: &[String]) -> Result<Option<PathBuf>, String> {
    Err("which game?".into())
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code, reason = "UIKit UIDocumentPickerViewController and delegate bindings")]
pub(crate) mod ios {
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    use objc2::rc::Retained;
    use objc2::runtime::{NSObject, ProtocolObject};
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_foundation::{NSArray, NSObjectProtocol, NSString, NSURL};
    use objc2_ui_kit::{
        UIApplication, UIDocumentPickerDelegate, UIDocumentPickerViewController, UIViewController,
        UIWindowScene,
    };
    use objc2_uniform_type_identifiers::UTType;

    type WakeFn = Box<dyn Fn() + Send + Sync>;

    #[derive(Default)]
    struct State {
        pending: Option<Option<PathBuf>>,
        wake: Option<WakeFn>,
        /// Retained delegate so UIKit's weak delegate pointer stays alive until dismissal.
        active_delegate: Option<usize>,
        /// Security-scoped URLs kept open for the lifetime of the process so ROM folders and
        /// picked files remain readable.
        scoped_urls: Vec<usize>,
    }

    fn state() -> &'static Mutex<State> {
        static STATE: OnceLock<Mutex<State>> = OnceLock::new();
        STATE.get_or_init(|| Mutex::new(State::default()))
    }

    fn deliver(picked: Option<PathBuf>, delegate_addr: usize) {
        let wake = {
            let mut st = state().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.pending = Some(picked);
            if st.active_delegate == Some(delegate_addr) {
                st.active_delegate = None;
            }
            st.wake.take()
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    struct DelegateIvars;

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "ForgeDocumentPickerDelegate"]
        #[ivars = DelegateIvars]
        struct PickerDelegate;

        unsafe impl NSObjectProtocol for PickerDelegate {}

        unsafe impl UIDocumentPickerDelegate for PickerDelegate {
            #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
            fn did_pick_urls(
                &self,
                _controller: &UIDocumentPickerViewController,
                urls: &NSArray<NSURL>,
            ) {
                let mut picked = None;
                if let Some(url) = urls.firstObject() {
                    let accessed = unsafe { url.startAccessingSecurityScopedResource() };
                    if accessed {
                        let ptr = Retained::into_raw(url.clone()) as usize;
                        let mut st =
                            state().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.scoped_urls.push(ptr);
                    }
                    if let Some(path) = url.path() {
                        picked = Some(PathBuf::from(path.to_string()));
                    }
                }
                deliver(picked, (self as *const Self) as usize);
            }

            #[unsafe(method(documentPickerWasCancelled:))]
            fn was_cancelled(&self, _controller: &UIDocumentPickerViewController) {
                deliver(None, (self as *const Self) as usize);
            }
        }
    );

    impl PickerDelegate {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(DelegateIvars);
            // SAFETY: standard `-[NSObject init]` on freshly allocated subclass.
            unsafe { msg_send![super(this), init] }
        }
    }

    /// Finds the frontmost `UIViewController` on the active iOS window scene.
    fn top_view_controller(mtm: MainThreadMarker) -> Option<Retained<UIViewController>> {
        let app = UIApplication::sharedApplication(mtm);
        let scenes = app.connectedScenes();
        for scene in scenes {
            if let Ok(window_scene) = scene.downcast::<UIWindowScene>() {
                let windows = window_scene.windows();
                for window in windows {
                    if let Some(mut vc) = window.rootViewController() {
                        while let Some(presented) = vc.presentedViewController() {
                            vc = presented;
                        }
                        return Some(vc);
                    }
                }
            }
        }
        None
    }

    fn present(types: Vec<Retained<UTType>>, wake: impl Fn() + Send + Sync + 'static) -> bool {
        let Some(mtm) = MainThreadMarker::new() else { return false };
        let Some(host) = top_view_controller(mtm) else { return false };
        let content_types = NSArray::from_retained_slice(&types);
        let picker = UIDocumentPickerViewController::initForOpeningContentTypes(
            UIDocumentPickerViewController::alloc(mtm),
            &content_types,
        );
        picker.setAllowsMultipleSelection(false);
        let delegate = PickerDelegate::new(mtm);
        picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let delegate_addr = (&*delegate as *const PickerDelegate) as usize;
        // Keep the delegate alive while UIKit holds a weak reference to it.
        let leaked = Retained::into_raw(delegate) as usize;
        {
            let mut st = state().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.pending = None;
            st.wake = Some(Box::new(wake));
            st.active_delegate = Some(leaked);
            let _ = delegate_addr;
        }
        host.presentViewController_animated_completion(&picker, true, None);
        true
    }

    /// Presents iOS's document picker for choosing a game file.
    pub(crate) fn start_pick_game(
        kinds: &[String],
        wake: impl Fn() + Send + Sync + 'static,
    ) -> bool {
        let mut types: Vec<Retained<UTType>> = kinds
            .iter()
            .filter_map(|kind| UTType::typeWithFilenameExtension(&NSString::from_str(kind)))
            .collect();
        // Always include generic item so custom/unregistered ROM extensions (.nes, .sfc, .gba,
        // .z64, .chd, etc.) remain selectable in Files.app!
        if let Some(item) = UTType::typeWithIdentifier(&NSString::from_str("public.item")) {
            types.push(item);
        }
        present(types, wake)
    }

    /// Presents iOS's document picker for choosing a folder of ROMs.
    pub(crate) fn start_pick_folder(wake: impl Fn() + Send + Sync + 'static) -> bool {
        let Some(folder) = UTType::typeWithIdentifier(&NSString::from_str("public.folder")) else {
            return false;
        };
        present(vec![folder], wake)
    }

    /// Takes the completed picker result, if the user has chosen a file/folder or cancelled.
    pub(crate) fn take_picked() -> Option<Option<PathBuf>> {
        let mut st = state().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.pending.take()
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
mod unix {
    use std::ffi::OsString;
    use std::io;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    use crate::dbus::{self, Bus, Reader, Writer};

    const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
    const FILE_CHOOSER: &str = "org.freedesktop.portal.FileChooser";
    const REQUEST: &str = "org.freedesktop.portal.Request";

    static TOKEN: AtomicU32 = AtomicU32::new(1);

    /// Opens the XDG Desktop Portal file chooser over the session bus.
    pub(super) fn pick_portal(emulator: &str, kinds: &[String]) -> io::Result<Option<PathBuf>> {
        let bus = Bus::session()?;
        pick_portal_on(bus, emulator, kinds)
    }

    /// Runs the `FileChooser.OpenFile` portal exchange on an already-connected bus.
    pub(super) fn pick_portal_on(
        mut bus: Bus,
        emulator: &str,
        kinds: &[String],
    ) -> io::Result<Option<PathBuf>> {
        // Subscribe to portal Request.Response signals before calling OpenFile so a fast answer
        // cannot arrive before our match rule is installed.
        let mut match_body = Writer::new();
        match_body
            .string("type='signal',interface='org.freedesktop.portal.Request',member='Response'");
        bus.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            ("s", match_body.bytes()),
        )?;

        let token =
            format!("emuforge_{}_{}", std::process::id(), TOKEN.fetch_add(1, Ordering::Relaxed));
        let title = format!("Open a game in {emulator}");
        let body = build_open_file_body(&title, &token, emulator, kinds);
        let reply =
            bus.call(PORTAL_DEST, PORTAL_PATH, FILE_CHOOSER, "OpenFile", ("ssa{sv}", &body))?;
        let request_path = reply
            .reader()
            .string()
            .ok_or_else(|| io::Error::other("OpenFile reply has no request path"))?;
        let _ = bus.unique_name();

        // A player can browse folders for minutes before choosing or cancelling.
        bus.set_read_timeout(None)?;
        loop {
            let message = bus.read_message()?;
            if message.kind == dbus::SIGNAL
                && message.path.as_deref() == Some(request_path.as_str())
                && message.interface.as_deref() == Some(REQUEST)
                && message.member.as_deref() == Some("Response")
            {
                return parse_response(&mut message.reader());
            }
        }
    }

    /// Encodes the `ssa{sv}` body for `org.freedesktop.portal.FileChooser.OpenFile`.
    fn build_open_file_body(title: &str, token: &str, emulator: &str, kinds: &[String]) -> Vec<u8> {
        let mut w = Writer::new();
        // parent_window: empty (no game window is open yet).
        w.string("");
        w.string(title);
        let globs = glob_patterns(kinds);
        let filter_name = format!("{emulator} games");
        w.array(8, |w| {
            w.record(|w| {
                w.string("handle_token");
                w.variant("s", |w| w.string(token));
            });
            w.record(|w| {
                w.string("multiple");
                w.variant("b", |w| w.bool(false));
            });
            if !globs.is_empty() {
                w.record(|w| {
                    w.string("filters");
                    w.variant("a(sa(us))", |w| {
                        w.array(8, |w| {
                            write_filter(w, &filter_name, &globs);
                            write_filter(w, "All files", &["*".to_owned()]);
                        });
                    });
                });
                w.record(|w| {
                    w.string("current_filter");
                    w.variant("(sa(us))", |w| {
                        write_filter(w, &filter_name, &globs);
                    });
                });
            }
        });
        w.bytes().to_vec()
    }

    fn write_filter(w: &mut Writer, name: &str, patterns: &[String]) {
        w.record(|w| {
            w.string(name);
            w.array(8, |w| {
                for pattern in patterns {
                    w.record(|w| {
                        // 0 = glob pattern in org.freedesktop.portal.FileChooser.
                        w.u32(0);
                        w.string(pattern);
                    });
                }
            });
        });
    }

    /// Parses a `Response (ua{sv})` signal body into the picked file path, or `None` on cancel.
    fn parse_response(r: &mut Reader<'_>) -> io::Result<Option<PathBuf>> {
        let code = r.u32().ok_or_else(|| io::Error::other("portal response has no status"))?;
        if code != 0 {
            return Ok(None);
        }
        let end =
            r.array_end(8).ok_or_else(|| io::Error::other("portal response has no results"))?;
        while r.position() < end {
            r.align(8).ok_or_else(|| io::Error::other("portal response is truncated"))?;
            let key =
                r.string().ok_or_else(|| io::Error::other("portal response key is malformed"))?;
            let sig = r
                .signature()
                .ok_or_else(|| io::Error::other("portal response signature is malformed"))?;
            if key == "uris" && sig == "as" {
                let uris_end =
                    r.array_end(4).ok_or_else(|| io::Error::other("portal uris are malformed"))?;
                while r.position() < uris_end {
                    let uri =
                        r.string().ok_or_else(|| io::Error::other("portal uri is malformed"))?;
                    if let Some(path) = file_uri_to_path(&uri) {
                        return Ok(Some(path));
                    }
                }
                return Ok(None);
            }
            r.skip_value(&sig).ok_or_else(|| {
                io::Error::other(format!("portal response field '{key}' ({sig}) cannot be read"))
            })?;
        }
        Ok(None)
    }

    /// Lower- and upper-case glob patterns (`*.nes`, `*.NES`) for each file extension.
    pub(super) fn glob_patterns(kinds: &[String]) -> Vec<String> {
        let mut patterns = Vec::with_capacity(kinds.len() * 2);
        for kind in kinds {
            let lower = format!("*.{}", kind.to_ascii_lowercase());
            let upper = format!("*.{}", kind.to_ascii_uppercase());
            if !patterns.contains(&lower) {
                patterns.push(lower);
            }
            if !patterns.contains(&upper) {
                patterns.push(upper);
            }
        }
        patterns
    }

    /// Converts a local `file://` URI (with percent-encoding) into a filesystem path.
    pub(super) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
        let rest = uri.strip_prefix("file://")?;
        let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
        if !path_part.starts_with('/') {
            return None;
        }
        let bytes = path_part.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] == b'%'
                && let Some(hex) =
                    bytes.get(at + 1..at + 3).and_then(|h| std::str::from_utf8(h).ok())
                && let Ok(byte) = u8::from_str_radix(hex, 16)
            {
                out.push(byte);
                at += 3;
                continue;
            }
            out.push(bytes[at]);
            at += 1;
        }
        Some(PathBuf::from(OsString::from_vec(out)))
    }

    /// Fallback using `kdialog` when no desktop portal is available. Returns `None` if `kdialog`
    /// is missing or could not run.
    pub(super) fn pick_kdialog(emulator: &str, kinds: &[String]) -> Option<Option<PathBuf>> {
        let title = format!("Open a game in {emulator}");
        let globs = glob_patterns(kinds);
        let mut cmd = Command::new("kdialog");
        cmd.args(["--title", &title, "--getopenfilename", ""]);
        if !globs.is_empty() {
            cmd.arg(format!("{emulator} games ({});;All files (*)", globs.join(" ")));
        }
        run_dialog(cmd, &[1])
    }

    /// Fallback using `zenity` when no desktop portal or `kdialog` is available.
    pub(super) fn pick_zenity(emulator: &str, kinds: &[String]) -> Option<Option<PathBuf>> {
        let title = format!("Open a game in {emulator}");
        let globs = glob_patterns(kinds);
        let mut cmd = Command::new("zenity");
        cmd.args(["--file-selection", &format!("--title={title}")]);
        if !globs.is_empty() {
            cmd.arg(format!("--file-filter={emulator} games | {}", globs.join(" ")));
            cmd.arg("--file-filter=All files | *");
        }
        run_dialog(cmd, &[1, 5])
    }

    fn run_dialog(mut cmd: Command, cancel_codes: &[i32]) -> Option<Option<PathBuf>> {
        let output = cmd.output().ok()?;
        if output.status.success() {
            let mut bytes = output.stdout;
            while matches!(bytes.last(), Some(b'\n' | b'\r')) {
                bytes.pop();
            }
            if bytes.is_empty() {
                return Some(None);
            }
            return Some(Some(PathBuf::from(OsString::from_vec(bytes))));
        }
        if output.status.code().is_some_and(|code| cancel_codes.contains(&code)) {
            return Some(None);
        }
        None
    }
}

/// Encodes the double-NUL-terminated UTF-16 filter string for Windows `GetOpenFileNameW`.
#[cfg(any(windows, test))]
fn windows_filter(emulator: &str, kinds: &[String]) -> Vec<u16> {
    let mut filter = String::new();
    if !kinds.is_empty() {
        let patterns: Vec<String> = kinds.iter().map(|k| format!("*.{k}")).collect();
        filter.push_str(&format!("{emulator} games\0{}\0", patterns.join(";")));
    }
    filter.push_str("All files\0*.*\0\0");
    filter.encode_utf16().collect()
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "a call to Windows' comdlg32")]
mod windows {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut c_void,
        h_instance: *mut c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *mut c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    pub(super) fn pick_game(emulator: &str, kinds: &[String]) -> Result<Option<PathBuf>, String> {
        let filter = super::windows_filter(emulator, kinds);
        let title: Vec<u16> = format!("Open a game in {emulator}\0").encode_utf16().collect();
        let mut file = vec![0u16; 32_768];
        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: std::ptr::null_mut(),
            h_instance: std::ptr::null_mut(),
            lpstr_filter: filter.as_ptr(),
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file.as_mut_ptr(),
            n_max_file: file.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: std::ptr::null(),
            lpstr_title: title.as_ptr(),
            flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: std::ptr::null(),
            l_cust_data: 0,
            lpfn_hook: std::ptr::null_mut(),
            lp_template_name: std::ptr::null(),
            pv_reserved: std::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };
        // SAFETY: `ofn` and the slices it points into (`filter`, `title`, `file`) remain valid
        // and pinned in place for the duration of the modal call.
        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        if ok != 0 {
            let end = file.iter().position(|&c| c == 0).unwrap_or(file.len());
            return Ok(Some(PathBuf::from(OsString::from_wide(&file[..end]))));
        }
        // SAFETY: thread-local error code from the preceding `GetOpenFileNameW` call.
        let err = unsafe { CommDlgExtendedError() };
        if err == 0 { Ok(None) } else { Err(format!("Windows file picker failed ({err:#x})")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_filter_lists_the_emulators_kinds_and_all_files() {
        let wide = windows_filter("nesemu", &["nes".into(), "zip".into()]);
        let decoded = String::from_utf16(&wide).unwrap();
        assert_eq!(decoded, "nesemu games\0*.nes;*.zip\0All files\0*.*\0\0");
        let empty = windows_filter("nesemu", &[]);
        assert_eq!(String::from_utf16(&empty).unwrap(), "All files\0*.*\0\0");
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
    mod unix_tests {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        use std::path::PathBuf;

        use super::super::unix::*;
        use crate::dbus::{self, Bus, Reader, Writer};

        #[test]
        fn file_uris_are_decoded_with_spaces_and_unicode() {
            assert_eq!(
                file_uri_to_path("file:///home/player/Super%20Mario%20%28USA%29.nes"),
                Some(PathBuf::from("/home/player/Super Mario (USA).nes"))
            );
            assert_eq!(
                file_uri_to_path("file://localhost/tmp/caf%C3%A9.zip"),
                Some(PathBuf::from("/tmp/café.zip"))
            );
            assert_eq!(file_uri_to_path("file://remote/share/game.nes"), None);
            assert_eq!(file_uri_to_path("https://example.com/game.nes"), None);
        }

        #[test]
        fn glob_patterns_cover_lower_and_upper_case() {
            assert_eq!(
                glob_patterns(&["nes".into(), "zip".into()]),
                ["*.nes", "*.NES", "*.zip", "*.ZIP"]
            );
        }

        /// Builds a raw D-Bus message (reply or signal) for the mock portal server.
        fn make_msg(
            kind: u8,
            serial: u32,
            reply_to: Option<u32>,
            signal: Option<(&str, &str, &str)>,
            sig: &str,
            body: &[u8],
        ) -> Vec<u8> {
            let mut msg = vec![b'l', kind, 0, 1];
            msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
            msg.extend_from_slice(&serial.to_le_bytes());
            let mut fields = Vec::new();
            let add_str = |fields: &mut Vec<u8>, code: u8, k: u8, val: &str| {
                while !(16 + fields.len()).is_multiple_of(8) {
                    fields.push(0);
                }
                fields.extend_from_slice(&[code, 1, k, 0]);
                if k == b'g' {
                    fields.push(val.len() as u8);
                    fields.extend_from_slice(val.as_bytes());
                    fields.push(0);
                } else {
                    while !(16 + fields.len()).is_multiple_of(4) {
                        fields.push(0);
                    }
                    fields.extend_from_slice(&(val.len() as u32).to_le_bytes());
                    fields.extend_from_slice(val.as_bytes());
                    fields.push(0);
                }
            };
            if let Some(r) = reply_to {
                fields.extend_from_slice(&[5, 1, b'u', 0]);
                fields.extend_from_slice(&r.to_le_bytes());
            }
            if let Some((path, iface, member)) = signal {
                add_str(&mut fields, 1, b'o', path);
                add_str(&mut fields, 2, b's', iface);
                add_str(&mut fields, 3, b's', member);
            }
            if !sig.is_empty() {
                add_str(&mut fields, 8, b'g', sig);
            }
            msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
            msg.extend_from_slice(&fields);
            while !msg.len().is_multiple_of(8) {
                msg.push(0);
            }
            msg.extend_from_slice(body);
            msg
        }

        fn read_msg(s: &mut UnixStream) -> (u32, Vec<u8>) {
            let mut fixed = [0u8; 16];
            s.read_exact(&mut fixed).unwrap();
            let body_len = u32::from_le_bytes(fixed[4..8].try_into().unwrap()) as usize;
            let serial = u32::from_le_bytes(fixed[8..12].try_into().unwrap());
            let fields_len = u32::from_le_bytes(fixed[12..16].try_into().unwrap()) as usize;
            let mut rest = vec![0u8; fields_len.next_multiple_of(8) + body_len];
            s.read_exact(&mut rest).unwrap();
            (serial, rest[fields_len.next_multiple_of(8)..].to_vec())
        }

        fn run_mock_portal(response_code: u32, uris: &[&str]) -> Option<PathBuf> {
            let (client, mut server) = UnixStream::pair().unwrap();
            let uris: Vec<String> = uris.iter().map(|u| (*u).to_owned()).collect();
            let handle = std::thread::spawn(move || {
                // Consume leading NUL + AUTH EXTERNAL line + BEGIN line.
                let mut byte = [0u8];
                server.read_exact(&mut byte).unwrap();
                assert_eq!(byte[0], 0);
                let mut line = Vec::new();
                while !line.ends_with(b"\r\n") {
                    server.read_exact(&mut byte).unwrap();
                    line.push(byte[0]);
                }
                server.write_all(b"OK 1234\r\n").unwrap();
                line.clear();
                while !line.ends_with(b"\r\n") {
                    server.read_exact(&mut byte).unwrap();
                    line.push(byte[0]);
                }
                assert_eq!(line, b"BEGIN\r\n");

                // 1. Hello
                let (serial, _) = read_msg(&mut server);
                let mut hello = Writer::new();
                hello.string(":1.99");
                server
                    .write_all(&make_msg(
                        dbus::METHOD_RETURN,
                        1,
                        Some(serial),
                        None,
                        "s",
                        hello.bytes(),
                    ))
                    .unwrap();

                // 2. AddMatch
                let (serial, _) = read_msg(&mut server);
                server
                    .write_all(&make_msg(dbus::METHOD_RETURN, 2, Some(serial), None, "", &[]))
                    .unwrap();

                // 3. OpenFile
                let (serial, open_body) = read_msg(&mut server);
                let mut r = Reader::new(&open_body, true);
                assert_eq!(r.string().as_deref(), Some(""));
                assert_eq!(r.string().as_deref(), Some("Open a game in nesemu"));
                let req_path = "/org/freedesktop/portal/desktop/request/1_99/test";
                let mut open_reply = Writer::new();
                open_reply.string(req_path);
                server
                    .write_all(&make_msg(
                        dbus::METHOD_RETURN,
                        3,
                        Some(serial),
                        None,
                        "o",
                        open_reply.bytes(),
                    ))
                    .unwrap();

                // 4. Response signal (with current_filter before uris, as KDE sends).
                let mut sig_body = Writer::new();
                sig_body.u32(response_code);
                sig_body.array(8, |w| {
                    w.record(|w| {
                        w.string("current_filter");
                        w.variant("(sa(us))", |w| {
                            w.record(|w| {
                                w.string("nesemu games");
                                w.array(8, |w| {
                                    w.record(|w| {
                                        w.u32(0);
                                        w.string("*.nes");
                                    });
                                });
                            });
                        });
                    });
                    if !uris.is_empty() {
                        w.record(|w| {
                            w.string("uris");
                            w.variant("as", |w| {
                                w.array(4, |w| {
                                    for uri in &uris {
                                        w.string(uri);
                                    }
                                });
                            });
                        });
                    }
                });
                server
                    .write_all(&make_msg(
                        dbus::SIGNAL,
                        4,
                        None,
                        Some((req_path, "org.freedesktop.portal.Request", "Response")),
                        "ua{sv}",
                        sig_body.bytes(),
                    ))
                    .unwrap();
            });
            let bus = Bus::on(client).unwrap();
            let got = pick_portal_on(bus, "nesemu", &["nes".into(), "zip".into()]).unwrap();
            handle.join().unwrap();
            got
        }

        #[test]
        fn portal_returns_picked_file_and_none_on_cancel() {
            assert_eq!(
                run_mock_portal(0, &["file:///games/Mario%20Bros..nes"]),
                Some(PathBuf::from("/games/Mario Bros..nes"))
            );
            assert_eq!(run_mock_portal(1, &[]), None);
        }
    }
}
