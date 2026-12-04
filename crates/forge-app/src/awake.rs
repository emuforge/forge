//! **Keeping the screen awake while a game runs**, as a player who holds a gamepad or watches a
//! movie touches no keyboard or mouse, which is all that a desktop counts. It is on only while
//! the game runs: not while it is paused in its menu, not after it stopped, and never after it
//! ended. Nothing is linked for it, and nothing is opened before a game first runs.
//!
//! | System | How |
//! |---|---|
//! | Linux | the desktop's `org.freedesktop.ScreenSaver.Inhibit` on the session's D-Bus (KDE Plasma has it; other desktops were not checked), spoken here over the bus's socket: no D-Bus library. The desktop lets go when the app's connection closes, so a crash leaves nothing behind |
//! | Android | the window's `FLAG_KEEP_SCREEN_ON` (`standalone::android`) |
//! | Windows | `SetThreadExecutionState` |
//! | macOS | an IOKit power assertion that keeps the display on |
//!
//! `FORGE_NO_AWAKE` turns it off, as it is for a test on a hidden screen (`tools/drive.py`): the
//! desktop of the person at the computer is not the hidden screen's.

/// Whether the app may keep the screen awake: not when `FORGE_NO_AWAKE` is set.
pub fn allowed() -> bool {
    std::env::var_os("FORGE_NO_AWAKE").is_none()
}

/// **Keeps the screen awake while it is told to.** Telling it the same again costs nothing, so a
/// loop can tell it every turn. It lets go when it is dropped.
pub struct Awake {
    /// What it was told last.
    on: bool,
    /// What it was told to say why, to the desktop. Android's flag and Windows' call say nothing.
    #[cfg_attr(any(target_os = "android", windows), allow(dead_code))]
    reason: String,
    #[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
    bus: Option<std::sync::mpsc::Sender<bool>>,
    #[cfg(target_os = "macos")]
    assertion: Option<u32>,
    /// What the window does on Android: set by the activity.
    #[cfg(target_os = "android")]
    #[allow(clippy::type_complexity)]
    window: Option<Box<dyn Fn(bool)>>,
}

impl std::fmt::Debug for Awake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Awake").field("on", &self.on).finish_non_exhaustive()
    }
}

impl Awake {
    /// Asleep until it is told otherwise. `app` names the app to the desktop, and `reason` says
    /// why, such as "Playing a game".
    pub fn new(app: &str, reason: &str) -> Self {
        Self {
            on: false,
            reason: format!("{app}\n{reason}"),
            #[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
            bus: None,
            #[cfg(target_os = "macos")]
            assertion: None,
            #[cfg(target_os = "android")]
            window: None,
        }
    }

    /// On Android, what turns the window's flag on and off.
    #[cfg(target_os = "android")]
    pub(crate) fn set_window(&mut self, window: Box<dyn Fn(bool)>) {
        self.window = Some(window);
    }

    /// Whether it keeps the screen awake now.
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// **Keeps the screen awake, or lets it sleep again.**
    pub fn set(&mut self, on: bool) {
        let on = on && allowed();
        if on == self.on {
            return;
        }
        self.on = on;
        log::debug!(target: "app", "the screen is kept awake: {on}");
        self.tell(on);
    }

    #[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
    fn tell(&mut self, on: bool) {
        if self.bus.is_none() {
            if !on {
                return;
            }
            let (app, reason) = self.reason.split_once('\n').unwrap_or((&self.reason, ""));
            self.bus = dbus::start(app.to_owned(), reason.to_owned());
        }
        if let Some(bus) = &self.bus
            && bus.send(on).is_err()
        {
            self.bus = None;
        }
    }

    #[cfg(target_os = "android")]
    fn tell(&mut self, on: bool) {
        if let Some(window) = &self.window {
            window(on);
        }
    }

    #[cfg(windows)]
    fn tell(&mut self, on: bool) {
        windows::set(on);
    }

    #[cfg(target_os = "macos")]
    fn tell(&mut self, on: bool) {
        match (on, self.assertion.take()) {
            (true, None) => {
                let (_, reason) = self.reason.split_once('\n').unwrap_or(("", &self.reason));
                self.assertion = macos::assert(reason);
            }
            (false, Some(id)) => macos::release(id),
            (_, kept) => self.assertion = kept,
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn tell(&mut self, _on: bool) {}
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// The desktop's screen saver on the session's D-Bus, from a thread of its own, as the bus can
/// be slow to answer and a game's frames must not wait for it.
#[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
pub(crate) mod dbus {
    use std::io::{self, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::{Sender, channel};
    use std::time::Duration;

    /// How long the bus has to answer.
    const WAIT: Duration = Duration::from_secs(3);

    const SCREEN_SAVER: &str = "org.freedesktop.ScreenSaver";
    const SCREEN_SAVER_PATH: &str = "/org/freedesktop/ScreenSaver";

    /// Starts the thread, which keeps the screen awake while the last thing that it was sent is
    /// `true`, and lets go when the sender is dropped.
    pub(crate) fn start(app: String, reason: String) -> Option<Sender<bool>> {
        let (send, told) = channel::<bool>();
        let spawned = std::thread::Builder::new().name("awake".into()).spawn(move || {
            let mut held: Option<(Bus, u32)> = None;
            while let Ok(mut on) = told.recv() {
                // Only the last of what came meanwhile counts.
                while let Ok(newer) = told.try_recv() {
                    on = newer;
                }
                match (on, held.take()) {
                    (true, None) => match inhibit(&app, &reason) {
                        Ok(inhibited) => held = Some(inhibited),
                        Err(e) => log::info!(target: "app", "the screen saver: {e}"),
                    },
                    (false, Some((mut bus, cookie))) => {
                        if let Err(e) =
                            bus.call_u32(SCREEN_SAVER, SCREEN_SAVER_PATH, "UnInhibit", cookie)
                        {
                            log::debug!(target: "app", "the screen saver: {e}");
                        }
                    }
                    (_, kept) => held = kept,
                }
            }
            // Closing the connection lets go of what it holds, whatever happened before.
            if let Some((mut bus, cookie)) = held {
                let _ = bus.call_u32(SCREEN_SAVER, SCREEN_SAVER_PATH, "UnInhibit", cookie);
            }
        });
        spawned.map_err(|e| log::warn!(target: "app", "cannot keep the screen awake: {e}")).ok()?;
        Some(send)
    }

    /// Asks the desktop to keep the screen awake, and says the connection and the cookie that let
    /// go of it.
    fn inhibit(app: &str, reason: &str) -> io::Result<(Bus, u32)> {
        let mut bus = Bus::session()?;
        let cookie = bus.call_ss(SCREEN_SAVER, SCREEN_SAVER_PATH, "Inhibit", app, reason)?;
        Ok((bus, cookie))
    }

    /// The session bus's address: `DBUS_SESSION_BUS_ADDRESS`, or `$XDG_RUNTIME_DIR/bus`.
    fn address() -> io::Result<UnixStream> {
        let given = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let runtime = std::env::var("XDG_RUNTIME_DIR").ok().map(|r| format!("unix:path={r}/bus"));
        let Some(address) = given.or(runtime) else {
            return Err(io::Error::other("there is no session bus"));
        };
        let mut last = io::Error::other(format!("the bus's address cannot be used: {address}"));
        // Each address that is offered is tried, in order.
        for one in address.split(';') {
            let Some(rest) = one.strip_prefix("unix:") else { continue };
            for part in rest.split(',') {
                if let Some(path) = part.strip_prefix("path=") {
                    match UnixStream::connect(unescape(path)) {
                        Ok(stream) => return Ok(stream),
                        Err(e) => last = e,
                    }
                }
                #[cfg(target_os = "linux")]
                if let Some(name) = part.strip_prefix("abstract=") {
                    use std::os::linux::net::SocketAddrExt;
                    let at = std::os::unix::net::SocketAddr::from_abstract_name(unescape(name))?;
                    match UnixStream::connect_addr(&at) {
                        Ok(stream) => return Ok(stream),
                        Err(e) => last = e,
                    }
                }
            }
        }
        Err(last)
    }

    /// An address's value, with its `%xx` as the bytes that they are.
    fn unescape(value: &str) -> String {
        let bytes = value.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            let hex = bytes.get(at + 1..at + 3).and_then(|h| std::str::from_utf8(h).ok());
            match (bytes[at], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
                (b'%', Some(byte)) => {
                    out.push(byte);
                    at += 3;
                }
                (byte, _) => {
                    out.push(byte);
                    at += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// A connection to the bus, after it said hello.
    pub(crate) struct Bus {
        stream: UnixStream,
        serial: u32,
    }

    /// A message's kinds.
    const METHOD_CALL: u8 = 1;
    const METHOD_RETURN: u8 = 2;
    const ERROR: u8 = 3;

    impl Bus {
        /// Connects to the session's bus.
        pub(crate) fn session() -> io::Result<Self> {
            Self::on(address()?)
        }

        /// Says who it is on a stream to a bus (`AUTH EXTERNAL`, by the user that the process
        /// runs as), and hello.
        pub(crate) fn on(stream: UnixStream) -> io::Result<Self> {
            stream.set_read_timeout(Some(WAIT))?;
            stream.set_write_timeout(Some(WAIT))?;
            let uid = {
                use std::os::unix::fs::MetadataExt;
                std::fs::metadata("/proc/self").map(|m| m.uid()).ok()
            };
            let id: String = match uid {
                Some(uid) => uid.to_string().bytes().map(|b| format!("{b:02x}")).collect(),
                None => String::new(),
            };
            let mut bus = Self { stream, serial: 0 };
            let auth =
                if id.is_empty() { "AUTH EXTERNAL".into() } else { format!("AUTH EXTERNAL {id}") };
            bus.stream.write_all(format!("\0{auth}\r\n").as_bytes())?;
            let mut answer = bus.line()?;
            if answer.starts_with("DATA") {
                // The bus asks for the id that it already has from the socket.
                bus.stream.write_all(b"DATA\r\n")?;
                answer = bus.line()?;
            }
            if !answer.starts_with("OK ") {
                return Err(io::Error::other(format!("the bus refused: {answer}")));
            }
            bus.stream.write_all(b"BEGIN\r\n")?;
            let hello = bus.call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "Hello",
                ("", &[]),
            )?;
            let _ = hello;
            Ok(bus)
        }

        /// A line of the bus's answer while it says who it is.
        fn line(&mut self) -> io::Result<String> {
            let mut line = Vec::new();
            let mut byte = [0u8];
            while !line.ends_with(b"\r\n") {
                self.stream.read_exact(&mut byte)?;
                line.push(byte[0]);
                if line.len() > 512 {
                    return Err(io::Error::other("the bus said too much"));
                }
            }
            Ok(String::from_utf8_lossy(&line[..line.len() - 2]).into_owned())
        }

        /// Calls a method whose arguments are two strings and whose answer is a number.
        fn call_ss(
            &mut self,
            to: &str,
            path: &str,
            method: &str,
            a: &str,
            b: &str,
        ) -> io::Result<u32> {
            let mut body = Vec::new();
            put_string(&mut body, a);
            put_string(&mut body, b);
            let answer = self.call(to, path, to, method, ("ss", &body))?;
            read_u32(&answer, 0).ok_or_else(|| io::Error::other("the answer has no number"))
        }

        /// Calls a method whose argument is a number.
        fn call_u32(&mut self, to: &str, path: &str, method: &str, value: u32) -> io::Result<()> {
            self.call(to, path, to, method, ("u", &value.to_le_bytes())).map(|_| ())
        }

        /// **Calls a method**, with its arguments' signature and their bytes, and gives the
        /// answer's bytes.
        fn call(
            &mut self,
            to: &str,
            path: &str,
            interface: &str,
            method: &str,
            (signature, body): (&str, &[u8]),
        ) -> io::Result<Vec<u8>> {
            self.serial += 1;
            let serial = self.serial;
            let message = method_call(serial, (to, path, interface, method), signature, body);
            self.stream.write_all(&message)?;
            // Signals can come before the answer, such as NameAcquired after Hello.
            loop {
                let (kind, reply_to, body) = self.read_message()?;
                if reply_to != Some(serial) {
                    continue;
                }
                return match kind {
                    METHOD_RETURN => Ok(body),
                    ERROR => {
                        let why = read_string(&body, 0).unwrap_or_default();
                        Err(io::Error::other(format!("{method}: {why}")))
                    }
                    _ => continue,
                };
            }
        }

        /// Reads a message: its kind, what it answers, and its body.
        fn read_message(&mut self) -> io::Result<(u8, Option<u32>, Vec<u8>)> {
            let mut fixed = [0u8; 16];
            self.stream.read_exact(&mut fixed)?;
            let little = fixed[0] == b'l';
            let number = |bytes: &[u8]| {
                let four = [bytes[0], bytes[1], bytes[2], bytes[3]];
                if little { u32::from_le_bytes(four) } else { u32::from_be_bytes(four) }
            };
            let body_len = number(&fixed[4..8]) as usize;
            let fields_len = number(&fixed[12..16]) as usize;
            if body_len > 1 << 20 || fields_len > 1 << 16 {
                return Err(io::Error::other("the bus sent a message too large"));
            }
            let mut rest = vec![0u8; fields_len.next_multiple_of(8) + body_len];
            self.stream.read_exact(&mut rest)?;
            let mut header = fixed.to_vec();
            header.extend_from_slice(&rest[..fields_len]);
            let reply_to = reply_serial(&header, little);
            let mut body = rest[fields_len.next_multiple_of(8)..].to_vec();
            if !little {
                // What is read from a body here is a number or a string's length.
                if body.len() >= 4 {
                    body[..4].reverse();
                }
            }
            Ok((fixed[1], reply_to, body))
        }
    }

    /// A method call's bytes, in the little-endian form.
    pub(crate) fn method_call(
        serial: u32,
        (to, path, interface, method): (&str, &str, &str, &str),
        signature: &str,
        body: &[u8],
    ) -> Vec<u8> {
        let mut message = vec![b'l', METHOD_CALL, 0, 1];
        message.extend_from_slice(&(body.len() as u32).to_le_bytes());
        message.extend_from_slice(&serial.to_le_bytes());
        let mut fields = Vec::new();
        let field = |fields: &mut Vec<u8>, code: u8, kind: u8, value: &str| {
            pad(fields, 8, 16);
            fields.extend_from_slice(&[code, 1, kind, 0]);
            if kind == b'g' {
                fields.push(value.len() as u8);
                fields.extend_from_slice(value.as_bytes());
                fields.push(0);
            } else {
                put_string_at(fields, value, 16);
            }
        };
        field(&mut fields, 1, b'o', path);
        field(&mut fields, 2, b's', interface);
        field(&mut fields, 3, b's', method);
        field(&mut fields, 6, b's', to);
        if !signature.is_empty() {
            field(&mut fields, 8, b'g', signature);
        }
        message.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        message.extend_from_slice(&fields);
        pad(&mut message, 8, 0);
        message.extend_from_slice(body);
        message
    }

    /// Pads `bytes` with zeros to a multiple of `align`, counting from `offset` bytes before it.
    fn pad(bytes: &mut Vec<u8>, align: usize, offset: usize) {
        while !(offset + bytes.len()).is_multiple_of(align) {
            bytes.push(0);
        }
    }

    /// A string in a body that starts at a multiple of 8.
    fn put_string(body: &mut Vec<u8>, text: &str) {
        put_string_at(body, text, 0);
    }

    fn put_string_at(bytes: &mut Vec<u8>, text: &str, offset: usize) {
        pad(bytes, 4, offset);
        bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
    }

    fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
        let four = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes([four[0], four[1], four[2], four[3]]))
    }

    fn read_string(bytes: &[u8], at: usize) -> Option<String> {
        let len = read_u32(bytes, at)? as usize;
        let text = bytes.get(at + 4..at + 4 + len)?;
        Some(String::from_utf8_lossy(text).into_owned())
    }

    /// What a message's header says it answers (its field 5), if anything.
    fn reply_serial(header: &[u8], little: bool) -> Option<u32> {
        let number = |at: usize| -> Option<u32> {
            let four: [u8; 4] = header.get(at..at + 4)?.try_into().ok()?;
            Some(if little { u32::from_le_bytes(four) } else { u32::from_be_bytes(four) })
        };
        let mut at = 16;
        while at < header.len() {
            at = at.next_multiple_of(8);
            let code = *header.get(at)?;
            let sig_len = *header.get(at + 1)? as usize;
            let kind = *header.get(at + 2)?;
            at += 2 + sig_len + 1;
            match kind {
                b'u' => {
                    at = at.next_multiple_of(4);
                    if code == 5 {
                        return number(at);
                    }
                    at += 4;
                }
                b's' | b'o' => {
                    at = at.next_multiple_of(4);
                    at += 4 + number(at)? as usize + 1;
                }
                b'g' => at += 1 + *header.get(at)? as usize + 1,
                _ => return None,
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_method_call_is_laid_out_as_the_bus_reads_it() {
            let mut body = Vec::new();
            put_string(&mut body, "app");
            put_string(&mut body, "why");
            let message = method_call(
                7,
                (SCREEN_SAVER, SCREEN_SAVER_PATH, SCREEN_SAVER, "Inhibit"),
                "ss",
                &body,
            );
            assert_eq!(&message[..4], &[b'l', 1, 0, 1]);
            assert_eq!(read_u32(&message, 4), Some(body.len() as u32));
            assert_eq!(read_u32(&message, 8), Some(7));
            let fields = read_u32(&message, 12).expect("fields") as usize;
            let body_at = (16 + fields).next_multiple_of(8);
            assert_eq!(&message[body_at..], &body[..]);
            assert_eq!(message.len() % 8, body.len() % 8);
            // The path's field: code 1, signature "o", then the string at a multiple of 4.
            assert_eq!(&message[16..20], &[1, 1, b'o', 0]);
            assert_eq!(read_string(&message, 20).as_deref(), Some(SCREEN_SAVER_PATH));
        }

        #[test]
        fn what_an_answer_answers_is_found_in_its_header() {
            // An answer's header: its sender (a string), then what it answers (5, "u", 9).
            let mut header = vec![b'l', 2, 1, 1, 4, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0];
            let mut fields = vec![7, 1, b's', 0];
            put_string_at(&mut fields, ":1.5", 20);
            pad(&mut fields, 8, 16);
            fields.extend_from_slice(&[5, 1, b'u', 0]);
            fields.extend_from_slice(&9u32.to_le_bytes());
            header[12..16].copy_from_slice(&(fields.len() as u32).to_le_bytes());
            header.extend_from_slice(&fields);
            assert_eq!(reply_serial(&header, true), Some(9));
        }

        #[test]
        fn an_address_is_unescaped() {
            assert_eq!(unescape("/run/user/1000/bus"), "/run/user/1000/bus");
            assert_eq!(unescape("/tmp/dbus%2dx"), "/tmp/dbus-x");
        }
    }
}

/// `SetThreadExecutionState`, on the thread that runs the game.
#[cfg(windows)]
#[allow(unsafe_code, reason = "a call to Windows' kernel32")]
mod windows {
    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }

    pub(super) fn set(on: bool) {
        let flags = if on {
            ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        // SAFETY: it takes flags by value and touches no memory of ours.
        if unsafe { SetThreadExecutionState(flags) } == 0 {
            log::info!(target: "app", "Windows did not keep the screen awake");
        }
    }
}

/// An IOKit assertion that keeps the display on.
#[cfg(target_os = "macos")]
#[allow(unsafe_code, reason = "calls to macOS' IOKit and CoreFoundation")]
mod macos {
    use std::ffi::{CString, c_char, c_void};

    type CFStringRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;
    const LEVEL_ON: u32 = 255;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFRelease(object: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: CFStringRef,
            level: u32,
            name: CFStringRef,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    fn string(text: &str) -> Option<CFStringRef> {
        let text = CString::new(text.replace('\0', " ")).ok()?;
        // SAFETY: the text is a C string that lives until the call returns, which copies it.
        let made = unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) };
        (!made.is_null()).then_some(made)
    }

    pub(super) fn assert(reason: &str) -> Option<u32> {
        let kind = string("PreventUserIdleDisplaySleep")?;
        let Some(name) = string(reason) else {
            // SAFETY: made above, and released once.
            unsafe { CFRelease(kind) };
            return None;
        };
        let mut id = 0u32;
        // SAFETY: both strings are valid, and `id` is written once.
        let result = unsafe { IOPMAssertionCreateWithName(kind, LEVEL_ON, name, &mut id) };
        // SAFETY: made above, and released once; the call keeps what it needs.
        unsafe {
            CFRelease(kind);
            CFRelease(name);
        }
        if result != 0 {
            log::info!(target: "app", "macOS did not keep the screen awake: {result}");
            return None;
        }
        Some(id)
    }

    pub(super) fn release(id: u32) {
        // SAFETY: the id is one that `assert` was given, released once.
        unsafe { IOPMAssertionRelease(id) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_it_is_told_and_telling_it_again_does_nothing() {
        let mut awake = Awake::new("forge-app", "a test");
        assert!(!awake.is_on());
        // No bus is asked while it is off.
        awake.set(false);
        #[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
        assert!(awake.bus.is_none());
    }
}
