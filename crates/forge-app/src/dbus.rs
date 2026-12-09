//! A small, zero-dependency D-Bus client over the session bus's Unix socket.
//!
//! Spoken directly over the socket so the app links no D-Bus library and stays portable across
//! Linux distributions (and bare containers). Used to keep the screen awake (`awake`) and to
//! open the desktop's file picker through `org.freedesktop.portal.FileChooser` (`picker`).

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// How long a normal D-Bus call has to answer.
const WAIT: Duration = Duration::from_secs(3);

/// A message's kinds, as the D-Bus specification numbers them.
pub(crate) const METHOD_CALL: u8 = 1;
pub(crate) const METHOD_RETURN: u8 = 2;
pub(crate) const ERROR: u8 = 3;
pub(crate) const SIGNAL: u8 = 4;

/// A connection to the session bus, after `Hello`.
pub(crate) struct Bus {
    stream: UnixStream,
    serial: u32,
    unique_name: String,
}

/// A message read from the bus.
pub(crate) struct Message {
    pub(crate) kind: u8,
    pub(crate) reply_to: Option<u32>,
    pub(crate) path: Option<String>,
    pub(crate) interface: Option<String>,
    pub(crate) member: Option<String>,
    pub(crate) little: bool,
    pub(crate) body: Vec<u8>,
}

impl Message {
    /// A reader over this message's body, in its own byte order.
    pub(crate) fn reader(&self) -> Reader<'_> {
        Reader::new(&self.body, self.little)
    }
}

impl Bus {
    /// Connects to the session's bus.
    pub(crate) fn session() -> io::Result<Self> {
        Self::on(address()?)
    }

    /// Says who it is on a stream to a bus (`AUTH EXTERNAL`, by the user that the process
    /// runs as), and calls `Hello`.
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
        let mut bus = Self { stream, serial: 0, unique_name: String::new() };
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
        bus.unique_name = hello.reader().string().unwrap_or_default();
        Ok(bus)
    }

    /// This connection's unique bus name, as `Hello` gave it (such as `:1.42`).
    pub(crate) fn unique_name(&self) -> &str {
        &self.unique_name
    }

    /// Changes how long reads wait. Pass `None` while waiting on a person (such as a file picker).
    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(timeout)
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

    /// Calls a method whose arguments are two strings and whose answer is a `u32`.
    pub(crate) fn call_ss(
        &mut self,
        to: &str,
        path: &str,
        method: &str,
        a: &str,
        b: &str,
    ) -> io::Result<u32> {
        let mut body = Writer::new();
        body.string(a);
        body.string(b);
        let answer = self.call(to, path, to, method, ("ss", body.bytes()))?;
        answer.reader().u32().ok_or_else(|| io::Error::other("the answer has no number"))
    }

    /// Calls a method whose argument is a `u32`.
    pub(crate) fn call_u32(
        &mut self,
        to: &str,
        path: &str,
        method: &str,
        value: u32,
    ) -> io::Result<()> {
        self.call(to, path, to, method, ("u", &value.to_le_bytes())).map(|_| ())
    }

    /// **Calls a method**, with its arguments' signature and their bytes, and gives the answer.
    pub(crate) fn call(
        &mut self,
        to: &str,
        path: &str,
        interface: &str,
        method: &str,
        (signature, body): (&str, &[u8]),
    ) -> io::Result<Message> {
        self.serial += 1;
        let serial = self.serial;
        let message = method_call(serial, (to, path, interface, method), signature, body);
        self.stream.write_all(&message)?;
        // Signals can come before the answer, such as NameAcquired after Hello.
        loop {
            let message = self.read_message()?;
            if message.reply_to != Some(serial) {
                continue;
            }
            return match message.kind {
                METHOD_RETURN => Ok(message),
                ERROR => {
                    let why = message.reader().string().unwrap_or_default();
                    Err(io::Error::other(format!("{method}: {why}")))
                }
                _ => continue,
            };
        }
    }

    /// Reads the next message from the bus.
    pub(crate) fn read_message(&mut self) -> io::Result<Message> {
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
        let fields = parse_header(&header, little);
        let body = rest[fields_len.next_multiple_of(8)..].to_vec();
        Ok(Message {
            kind: fixed[1],
            reply_to: fields.reply_to,
            path: fields.path,
            interface: fields.interface,
            member: fields.member,
            little,
            body,
        })
    }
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

fn put_string_at(bytes: &mut Vec<u8>, text: &str, offset: usize) {
    pad(bytes, 4, offset);
    bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
    bytes.extend_from_slice(text.as_bytes());
    bytes.push(0);
}

#[derive(Default)]
struct Header {
    reply_to: Option<u32>,
    path: Option<String>,
    interface: Option<String>,
    member: Option<String>,
}

/// Reads the header fields that callers inspect (`path`, `interface`, `member`, `reply_serial`).
fn parse_header(header: &[u8], little: bool) -> Header {
    let mut out = Header::default();
    let number = |at: usize| -> Option<u32> {
        let four: [u8; 4] = header.get(at..at + 4)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(four) } else { u32::from_be_bytes(four) })
    };
    let text = |at: usize| -> Option<(String, usize)> {
        let len = number(at)? as usize;
        let bytes = header.get(at + 4..at + 4 + len)?;
        Some((String::from_utf8_lossy(bytes).into_owned(), at + 4 + len + 1))
    };
    let mut at = 16;
    while at < header.len() {
        at = at.next_multiple_of(8);
        let Some(&code) = header.get(at) else { break };
        let Some(&sig_len) = header.get(at + 1) else { break };
        let Some(&kind) = header.get(at + 2) else { break };
        at += 2 + sig_len as usize + 1;
        match kind {
            b'u' => {
                at = at.next_multiple_of(4);
                let Some(value) = number(at) else { break };
                if code == 5 {
                    out.reply_to = Some(value);
                }
                at += 4;
            }
            b's' | b'o' => {
                at = at.next_multiple_of(4);
                let Some((value, next)) = text(at) else { break };
                match code {
                    1 => out.path = Some(value),
                    2 => out.interface = Some(value),
                    3 => out.member = Some(value),
                    _ => {}
                }
                at = next;
            }
            b'g' => {
                let Some(&len) = header.get(at) else { break };
                at += 1 + len as usize + 1;
            }
            _ => break,
        }
    }
    out
}

/// Writes a D-Bus message body in little-endian wire format (starting at an 8-byte boundary).
#[derive(Default)]
pub(crate) struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn pad(&mut self, align: usize) {
        pad(&mut self.bytes, align, 0);
    }

    pub(crate) fn u32(&mut self, value: u32) {
        self.pad(4);
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn bool(&mut self, value: bool) {
        self.u32(u32::from(value));
    }

    pub(crate) fn string(&mut self, text: &str) {
        put_string_at(&mut self.bytes, text, 0);
    }

    pub(crate) fn signature(&mut self, sig: &str) {
        self.bytes.push(sig.len() as u8);
        self.bytes.extend_from_slice(sig.as_bytes());
        self.bytes.push(0);
    }

    /// Writes a D-Bus array whose elements have alignment `elem_align`.
    pub(crate) fn array(&mut self, elem_align: usize, write: impl FnOnce(&mut Self)) {
        self.pad(4);
        let len_at = self.bytes.len();
        self.bytes.extend_from_slice(&0u32.to_le_bytes());
        // D-Bus aligns the array body to the element type even when empty; the length excludes
        // this padding.
        self.pad(elem_align);
        let start = self.bytes.len();
        write(self);
        let len = (self.bytes.len() - start) as u32;
        self.bytes[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
    }

    /// Writes a D-Bus struct or dict entry (always aligned to 8 bytes).
    pub(crate) fn record(&mut self, write: impl FnOnce(&mut Self)) {
        self.pad(8);
        write(self);
    }

    /// Writes a D-Bus variant: signature `g` followed by its value.
    pub(crate) fn variant(&mut self, sig: &str, write: impl FnOnce(&mut Self)) {
        self.signature(sig);
        write(self);
    }
}

/// Reads a D-Bus message body in either byte order.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    little: bool,
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8], little: bool) -> Self {
        Self { bytes, little, at: 0 }
    }

    pub(crate) fn position(&self) -> usize {
        self.at
    }

    pub(crate) fn align(&mut self, align: usize) -> Option<()> {
        let next = self.at.checked_next_multiple_of(align)?;
        if next > self.bytes.len() {
            return None;
        }
        self.at = next;
        Some(())
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        self.align(4)?;
        let four: [u8; 4] = self.bytes.get(self.at..self.at + 4)?.try_into().ok()?;
        self.at += 4;
        Some(if self.little { u32::from_le_bytes(four) } else { u32::from_be_bytes(four) })
    }

    pub(crate) fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let text = self.bytes.get(self.at..self.at + len)?;
        // Followed by a NUL byte.
        if *self.bytes.get(self.at + len)? != 0 {
            return None;
        }
        self.at += len + 1;
        Some(String::from_utf8_lossy(text).into_owned())
    }

    pub(crate) fn signature(&mut self) -> Option<String> {
        let len = *self.bytes.get(self.at)? as usize;
        let text = self.bytes.get(self.at + 1..self.at + 1 + len)?;
        if *self.bytes.get(self.at + 1 + len)? != 0 {
            return None;
        }
        self.at += 1 + len + 1;
        Some(String::from_utf8_lossy(text).into_owned())
    }

    /// Reads an array's byte length, aligns to `elem_align`, and gives the end offset of its body.
    pub(crate) fn array_end(&mut self, elem_align: usize) -> Option<usize> {
        let len = self.u32()? as usize;
        self.align(elem_align)?;
        let end = self.at.checked_add(len)?;
        (end <= self.bytes.len()).then_some(end)
    }

    /// Advances past one complete D-Bus value described by `sig`.
    pub(crate) fn skip_value(&mut self, sig: &str) -> Option<()> {
        let mut rest = sig.as_bytes();
        self.skip_one(&mut rest, 0)?;
        rest.is_empty().then_some(())
    }

    fn skip_one(&mut self, sig: &mut &[u8], depth: usize) -> Option<()> {
        if depth > 32 {
            return None;
        }
        let (&first, tail) = sig.split_first()?;
        *sig = tail;
        match first {
            b'y' => self.skip_fixed(1, 1),
            b'n' | b'q' => self.skip_fixed(2, 2),
            b'b' | b'i' | b'u' | b'h' => self.skip_fixed(4, 4),
            b'x' | b't' | b'd' => self.skip_fixed(8, 8),
            b's' | b'o' => {
                let len = self.u32()? as usize;
                let end = self.at.checked_add(len)?.checked_add(1)?;
                (end <= self.bytes.len()).then(|| self.at = end)
            }
            b'g' => {
                let len = *self.bytes.get(self.at)? as usize;
                let end = self.at.checked_add(1 + len + 1)?;
                (end <= self.bytes.len()).then(|| self.at = end)
            }
            b'v' => {
                let inner = self.signature()?;
                let mut inner_bytes = inner.as_bytes();
                self.skip_one(&mut inner_bytes, depth + 1)?;
                inner_bytes.is_empty().then_some(())
            }
            b'a' => {
                let elem_align = sig_align(sig)?;
                let end = self.array_end(elem_align)?;
                // Consume the element signature once so caller's `sig` advances past `aT`.
                let mut elem = *sig;
                consume_sig(&mut elem, depth + 1)?;
                *sig = elem;
                self.at = end;
                Some(())
            }
            b'(' | b'{' => {
                let close = if first == b'(' { b')' } else { b'}' };
                self.align(8)?;
                while *sig.first()? != close {
                    self.skip_one(sig, depth + 1)?;
                }
                *sig = &sig[1..];
                Some(())
            }
            _ => None,
        }
    }

    fn skip_fixed(&mut self, align: usize, size: usize) -> Option<()> {
        self.align(align)?;
        let end = self.at.checked_add(size)?;
        (end <= self.bytes.len()).then(|| self.at = end)
    }
}

/// Alignment of the first complete D-Bus type in `sig`.
fn sig_align(sig: &[u8]) -> Option<usize> {
    match *sig.first()? {
        b'y' | b'g' | b'v' => Some(1),
        b'n' | b'q' => Some(2),
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => Some(4),
        b'x' | b't' | b'd' | b'(' | b'{' => Some(8),
        _ => None,
    }
}

/// Advances `sig` past one complete D-Bus type without reading any data.
fn consume_sig(sig: &mut &[u8], depth: usize) -> Option<()> {
    if depth > 32 {
        return None;
    }
    let (&first, tail) = sig.split_first()?;
    *sig = tail;
    match first {
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b'h' | b's' | b'o'
        | b'g' | b'v' => Some(()),
        b'a' => consume_sig(sig, depth + 1),
        b'(' | b'{' => {
            let close = if first == b'(' { b')' } else { b'}' };
            while *sig.first()? != close {
                consume_sig(sig, depth + 1)?;
            }
            *sig = &sig[1..];
            Some(())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_call_is_laid_out_as_the_bus_reads_it() {
        let mut body = Writer::new();
        body.string("app");
        body.string("why");
        let message = method_call(
            7,
            (
                "org.freedesktop.ScreenSaver",
                "/org/freedesktop/ScreenSaver",
                "org.freedesktop.ScreenSaver",
                "Inhibit",
            ),
            "ss",
            body.bytes(),
        );
        assert_eq!(&message[..4], &[b'l', 1, 0, 1]);
        assert_eq!(Reader::new(&message[4..8], true).u32(), Some(body.bytes().len() as u32));
        assert_eq!(Reader::new(&message[8..12], true).u32(), Some(7));
        let fields = Reader::new(&message[12..16], true).u32().expect("fields") as usize;
        let body_at = (16 + fields).next_multiple_of(8);
        assert_eq!(&message[body_at..], body.bytes());
        assert_eq!(message.len() % 8, body.bytes().len() % 8);
        let parsed = parse_header(&message[..16 + fields], true);
        assert_eq!(parsed.path.as_deref(), Some("/org/freedesktop/ScreenSaver"));
        assert_eq!(parsed.interface.as_deref(), Some("org.freedesktop.ScreenSaver"));
        assert_eq!(parsed.member.as_deref(), Some("Inhibit"));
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
        assert_eq!(parse_header(&header, true).reply_to, Some(9));
    }

    #[test]
    fn an_address_is_unescaped() {
        assert_eq!(unescape("/run/user/1000/bus"), "/run/user/1000/bus");
        assert_eq!(unescape("/tmp/dbus%2dx"), "/tmp/dbus-x");
    }

    #[test]
    fn skipping_a_nested_portal_filter_leaves_the_next_dict_entry_aligned() {
        // Simulates a portal Response body `ua{sv}` where `current_filter` (`(sa(us))`)
        // comes before `uris` (`as`).
        let mut w = Writer::new();
        w.u32(0);
        w.array(8, |w| {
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
            w.record(|w| {
                w.string("uris");
                w.variant("as", |w| {
                    w.array(4, |w| {
                        w.string("file:///tmp/a.nes");
                    });
                });
            });
        });
        let mut r = Reader::new(w.bytes(), true);
        assert_eq!(r.u32(), Some(0));
        let end = r.array_end(8).unwrap();
        let mut uris = Vec::new();
        while r.position() < end {
            r.align(8).unwrap();
            let key = r.string().unwrap();
            let sig = r.signature().unwrap();
            if key == "uris" && sig == "as" {
                let uend = r.array_end(4).unwrap();
                while r.position() < uend {
                    uris.push(r.string().unwrap());
                }
            } else {
                r.skip_value(&sig).unwrap();
            }
        }
        assert_eq!(uris, ["file:///tmp/a.nes"]);
    }
}
