//! Savestates: the byte stream every part of the machine writes its state to
//! and reads it back from.
//!
//! One function per type serves both directions ([`Stateful::state`] with a
//! [`StateIo`] that is either saving or loading), so what is saved and what
//! is loaded cannot drift apart. Values are little-endian and unpadded;
//! sequences carry their length. The stream is cut into sections
//! ([`StateIo::section`]), each a four-letter tag, a version and a length, so
//! a reader checks it is where the writer was and a part can tell an older
//! layout of its own.
//!
//! A load that runs off the end or meets a wrong tag marks the stream failed
//! ([`StateIo::failed`]) and from then on reads zeroes: the caller checks
//! once at the end. A machine is loaded in place, so the whole stream is
//! checked ([`check`]) before anything is replaced.
//!
//! [`pack`] and [`unpack`] put a state in a file: they name the emulator and the game, and find
//! damage. This is xbemu's way to save states, from its commit 1b98463.
#![forbid(unsafe_code)]

use std::collections::VecDeque;

/// The first bytes of a file with a savestate.
const MAGIC: [u8; 8] = *b"EMUFORG\x01";

/// FNV-1a. It is for finding damage, and not for telling who made something.
fn hash(data: &[u8]) -> u64 {
    data.iter()
        .fold(0xCBF2_9CE4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3))
}

/// What a file says of its state, before the state itself.
fn header(io: &mut StateIo, emulator: &mut String, game: &mut String, sum: &mut u64) {
    io.section(*b"FILE", 1, |io, _| {
        emulator.state(io);
        game.state(io);
        sum.state(io);
    });
}

/// Makes a file of a state. The game's id keeps it from being loaded into another one.
#[must_use]
pub fn pack(emulator: &str, game: &str, state: &[u8]) -> Vec<u8> {
    let mut io = StateIo::save();
    header(&mut io, &mut emulator.into(), &mut game.into(), &mut hash(state));
    [&MAGIC, &*io.into_bytes(), state].concat()
}

/// Takes the state out of a file, if it is whole and is this game's on this emulator.
///
/// # Errors
/// What is wrong, in words for the player.
pub fn unpack<'a>(file: &'a [u8], emulator: &str, game: &str) -> Result<&'a [u8], String> {
    let rest = file.strip_prefix(&MAGIC).ok_or("this is not a savestate")?;
    let (mut its_emulator, mut its_game, mut sum) = (String::new(), String::new(), 0);
    let mut io = StateIo::load(rest.to_vec());
    header(&mut io, &mut its_emulator, &mut its_game, &mut sum);
    if let Some(why) = io.failed() {
        return Err(format!("the savestate cannot be read: {why}"));
    }
    if its_emulator != emulator {
        return Err(format!("this savestate is {its_emulator}'s"));
    }
    if its_game != game {
        return Err("this savestate is another game's".into());
    }
    let state = &rest[io.pos..];
    if hash(state) != sum {
        return Err("the savestate is damaged".into());
    }
    Ok(state)
}

/// A stream being written or read.
#[derive(Debug)]
pub struct StateIo {
    buf: Vec<u8>,
    pos: usize,
    loading: bool,
    /// Where the open section ends (loading).
    limit: usize,
    error: Option<String>,
    /// Probing: the shape of what was visited, instead of its bytes.
    shape: Option<String>,
}

impl StateIo {
    /// An empty stream to save into.
    #[must_use]
    pub const fn save() -> Self {
        Self { buf: Vec::new(), pos: 0, loading: false, limit: 0, error: None, shape: None }
    }

    /// The same, in memory that is used again.
    #[must_use]
    pub fn save_into(mut buf: Vec<u8>) -> Self {
        buf.clear();
        Self { buf, ..Self::save() }
    }

    /// A stream to load from.
    #[must_use]
    pub fn load(bytes: Vec<u8>) -> Self {
        let limit = bytes.len();
        Self { buf: bytes, pos: 0, loading: true, limit, error: None, shape: None }
    }

    /// A stream that keeps no bytes, only the shape of what is saved into
    /// it ([`StateIo::shape`]): for the tests that pin a section's layout.
    #[must_use]
    pub const fn probe() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            loading: false,
            limit: 0,
            error: None,
            shape: Some(String::new()),
        }
    }

    /// What a probe saw: the byte counts in order, with sequences, options
    /// and sections marked, whatever the values were. Two layouts with the
    /// same shape read each other's bytes; a field added, removed, moved or
    /// resized changes it.
    #[must_use]
    pub fn shape(&self) -> &str {
        self.shape.as_deref().unwrap_or("")
    }

    /// [`StateIo::shape`] as a number (FNV-1a), for a test to record.
    #[must_use]
    pub fn shape_hash(&self) -> u64 {
        self.shape().bytes().fold(0xCBF2_9CE4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3)
        })
    }

    /// Adds to a probe's shape; whether this is a probe.
    fn note(&mut self, mark: &str) -> bool {
        match &mut self.shape {
            Some(shape) => {
                shape.push_str(mark);
                true
            }
            None => false,
        }
    }

    /// Whether values are read from the stream (else written to it).
    #[must_use]
    pub const fn loading(&self) -> bool {
        self.loading
    }

    /// Loading, whether the current section (or the stream) has bytes left to read: a section
    /// that ends early was written before later fields were added, which keep their defaults.
    /// Saving or probing, always true.
    #[must_use]
    pub const fn has_more(&self) -> bool {
        !self.loading || self.pos < self.limit
    }

    /// The first thing that went wrong, if anything did.
    #[must_use]
    pub fn failed(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Marks the stream failed (the first reason is kept).
    pub fn fail(&mut self, why: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(why.into());
        }
    }

    /// The bytes written.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Raw bytes, their number known to both sides.
    pub fn bytes(&mut self, data: &mut [u8]) {
        if self.shape.is_some() {
            let mark = format!("{},", data.len());
            self.note(&mark);
            return;
        }
        if self.loading {
            let end = self.pos.saturating_add(data.len());
            if end > self.limit {
                self.fail(format!("the state ends {} bytes early", end - self.limit));
                data.fill(0);
                return;
            }
            data.copy_from_slice(&self.buf[self.pos..end]);
            self.pos = end;
        } else {
            self.buf.extend_from_slice(data);
        }
    }

    /// A byte string with its length.
    pub fn blob(&mut self, data: &mut Vec<u8>) {
        if self.note("blob,") {
            return;
        }
        let mut n = data.len() as u64;
        n.state(self);
        if self.loading {
            if n > (self.limit - self.pos.min(self.limit)) as u64 {
                self.fail("a byte string runs past the state's end");
                data.clear();
                return;
            }
            data.resize(n as usize, 0);
        }
        self.bytes(data);
    }

    /// One value, either way.
    pub fn io<T: Stateful>(&mut self, value: &mut T) {
        value.state(self);
    }

    /// A section: `tag`, `version` and its length, then what `body` writes or
    /// reads. Loading, `body` gets the version the section was written with
    /// (at most `version`: a newer one fails), and whatever it leaves unread
    /// is skipped.
    pub fn section(&mut self, tag: [u8; 4], version: u32, body: impl FnOnce(&mut Self, u32)) {
        if self.shape.is_some() {
            let mark = format!("{}v{version}{{", String::from_utf8_lossy(&tag));
            self.note(&mark);
            body(self, version);
            self.note("}");
            return;
        }
        if self.loading {
            let mut got = [0u8; 4];
            self.bytes(&mut got);
            let (mut v, mut len) = (0u32, 0u64);
            v.state(self);
            len.state(self);
            if self.error.is_some() {
                return;
            }
            let name = String::from_utf8_lossy(&tag).into_owned();
            if got != tag {
                self.fail(format!(
                    "section {name} expected, {} found",
                    String::from_utf8_lossy(&got)
                ));
                return;
            }
            if v == 0 || v > version {
                self.fail(format!(
                    "section {name} is version {v}, this build reads up to {version}"
                ));
                return;
            }
            let end = self.pos as u64 + len;
            if end > self.limit as u64 {
                self.fail(format!("section {name} runs past the state's end"));
                return;
            }
            let outer = std::mem::replace(&mut self.limit, end as usize);
            body(self, v);
            self.pos = end as usize;
            self.limit = outer;
        } else {
            self.buf.extend_from_slice(&tag);
            self.buf.extend_from_slice(&version.to_le_bytes());
            let at = self.buf.len();
            self.buf.extend_from_slice(&0u64.to_le_bytes());
            body(self, version);
            let len = (self.buf.len() - at - 8) as u64;
            self.buf[at..at + 8].copy_from_slice(&len.to_le_bytes());
        }
    }

    /// Loading, peeks the 4-byte tag of the next unread section without advancing the cursor.
    /// Returns `None` while saving, probing, after an error, or when fewer than 16 bytes remain.
    #[must_use]
    pub fn peek_section(&self) -> Option<[u8; 4]> {
        if !self.loading || self.error.is_some() || self.pos.saturating_add(16) > self.limit {
            return None;
        }
        let s = &self.buf[self.pos..self.pos + 4];
        Some([s[0], s[1], s[2], s[3]])
    }

    /// Loading, skips one whole section regardless of its tag or version, checking that its
    /// header and payload stay within the stream bounds. Used when loading cross-backend
    /// savestates (for example desktop `RDP ` vs WebAssembly `PRDP` in `n64emu`).
    pub fn skip_section(&mut self) {
        if !self.loading || self.error.is_some() {
            return;
        }
        let mut got = [0u8; 4];
        self.bytes(&mut got);
        let (mut v, mut len) = (0u32, 0u64);
        v.state(self);
        len.state(self);
        if self.error.is_some() {
            return;
        }
        if v == 0 {
            self.fail(format!("section {} has invalid version 0", String::from_utf8_lossy(&got)));
            return;
        }
        let end = self.pos as u64 + len;
        if end > self.limit as u64 {
            self.fail(format!(
                "section {} runs past the state's end",
                String::from_utf8_lossy(&got)
            ));
            return;
        }
        self.pos = end as usize;
    }
}

/// Walks a stream's sections without reading them: the tags in order, or why
/// the stream is not a whole savestate. `bytes` starts after the header the
/// caller wrote.
pub fn check(bytes: &[u8]) -> Result<Vec<[u8; 4]>, String> {
    let mut tags = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let head = bytes.get(pos..pos + 16).ok_or("a section header is cut short")?;
        let tag = [head[0], head[1], head[2], head[3]];
        let len = u64::from_le_bytes(head[8..16].try_into().expect("8 bytes"));
        let end = (pos as u64 + 16).checked_add(len).filter(|&e| e <= bytes.len() as u64);
        let Some(end) = end else {
            return Err(format!("section {} is cut short", String::from_utf8_lossy(&tag)));
        };
        tags.push(tag);
        pos = end as usize;
    }
    Ok(tags)
}

/// A value that can be saved to and loaded from a [`StateIo`].
pub trait Stateful {
    /// Writes the value, or replaces it with the stream's.
    fn state(&mut self, io: &mut StateIo);
    /// The same for each of these, in order.
    fn states(all: &mut [Self], io: &mut StateIo)
    where
        Self: Sized,
    {
        all.iter_mut().for_each(|v| v.state(io));
    }
}

impl Stateful for u8 {
    fn state(&mut self, io: &mut StateIo) {
        io.bytes(std::slice::from_mut(self));
    }
    /// Bytes are copied together. A probe sees them one at a time, as their layout is.
    fn states(all: &mut [Self], io: &mut StateIo) {
        if io.shape.is_some() {
            all.iter_mut().for_each(|v| v.state(io));
        } else {
            io.bytes(all);
        }
    }
}

macro_rules! numbers {
    ($($t:ty),*) => {$(
        impl Stateful for $t {
            fn state(&mut self, io: &mut StateIo) {
                let mut b = self.to_le_bytes();
                io.bytes(&mut b);
                if io.loading() {
                    *self = <$t>::from_le_bytes(b);
                }
            }
        }
    )*};
}
numbers!(u16, u32, u64, i8, i16, i32, i64, f32, f64);

impl Stateful for bool {
    fn state(&mut self, io: &mut StateIo) {
        let mut b = u8::from(*self);
        b.state(io);
        if io.loading() {
            *self = b != 0;
        }
    }
}

impl Stateful for usize {
    fn state(&mut self, io: &mut StateIo) {
        let mut v = *self as u64;
        v.state(io);
        if io.loading() {
            *self = v as usize;
        }
    }
}

impl Stateful for String {
    fn state(&mut self, io: &mut StateIo) {
        let mut b = std::mem::take(self).into_bytes();
        io.blob(&mut b);
        *self = String::from_utf8_lossy(&b).into_owned();
    }
}

impl<T: Stateful + Default> Stateful for Option<T> {
    fn state(&mut self, io: &mut StateIo) {
        if io.note("opt(") {
            T::default().state(io);
            io.note(")");
            return;
        }
        let mut some = self.is_some();
        some.state(io);
        if io.loading() {
            *self = some.then(T::default);
        }
        if let Some(v) = self {
            v.state(io);
        }
    }
}

/// A sequence's length, sane for what is left of the stream.
fn length(io: &mut StateIo, len: usize) -> usize {
    let mut n = len as u64;
    n.state(io);
    if io.loading() && n > (io.limit - io.pos.min(io.limit)) as u64 {
        io.fail("a sequence is longer than what is left of the state");
        return 0;
    }
    n as usize
}

impl<T: Stateful + Default> Stateful for Vec<T> {
    fn state(&mut self, io: &mut StateIo) {
        if io.note("seq(") {
            T::default().state(io);
            io.note(")");
            return;
        }
        let n = length(io, self.len());
        if io.loading() {
            self.clear();
            self.resize_with(n, T::default);
        }
        for v in self.iter_mut() {
            v.state(io);
        }
    }
}

impl<T: Stateful + Default> Stateful for VecDeque<T> {
    fn state(&mut self, io: &mut StateIo) {
        if io.note("seq(") {
            T::default().state(io);
            io.note(")");
            return;
        }
        let n = length(io, self.len());
        if io.loading() {
            self.clear();
            self.resize_with(n, T::default);
        }
        for v in self.iter_mut() {
            v.state(io);
        }
    }
}

impl<T: Stateful + ?Sized> Stateful for Box<T> {
    fn state(&mut self, io: &mut StateIo) {
        (**self).state(io);
    }
}

impl<T: Stateful, const N: usize> Stateful for [T; N] {
    fn state(&mut self, io: &mut StateIo) {
        T::states(self, io);
    }
}

impl<A: Stateful, B: Stateful> Stateful for (A, B) {
    fn state(&mut self, io: &mut StateIo) {
        self.0.state(io);
        self.1.state(io);
    }
}

impl<A: Stateful, B: Stateful, C: Stateful> Stateful for (A, B, C) {
    fn state(&mut self, io: &mut StateIo) {
        self.0.state(io);
        self.1.state(io);
        self.2.state(io);
    }
}

/// Implements [`Stateful`] for a struct by naming the fields that are state,
/// in order: `state_fields!(Thread { id, priority, wait });`. Fields left out
/// keep the value they have (what a boot made).
#[macro_export]
macro_rules! state_fields {
    ($t:ty { $($f:ident),* $(,)? }) => {
        impl $crate::Stateful for $t {
            fn state(&mut self, io: &mut $crate::StateIo) {
                $( $crate::Stateful::state(&mut self.$f, io); )*
            }
        }
    };
}

/// Implements [`Stateful`] for a struct when **every** field is named, so that a new one cannot be
/// forgotten: it does not compile until the field is saved or skipped.
/// `state_struct!(Timer { count, running } skip { table });` A skipped field keeps the value
/// it has, so it is for what never changes or is made again.
#[macro_export]
macro_rules! state_struct {
    ($t:ident { $($f:ident),* $(,)? } $(skip { $($s:ident),* $(,)? })?) => {
        impl $crate::Stateful for $t {
            fn state(&mut self, io: &mut $crate::StateIo) {
                let Self { $($f,)* $($($s: _,)*)? } = self;
                $( $crate::Stateful::state($f, io); )*
            }
        }
    };
}

/// Implements [`Stateful`] for an enum whose variants have no values, as a byte: 0 for the first
/// one named, and so on. Every variant has to be named, and a new one goes last. A byte that is
/// none of them fails the stream, and the value stays as it was.
/// `state_enum!(Mode { Read, Write });`
#[macro_export]
macro_rules! state_enum {
    ($t:ident { $($v:ident),+ $(,)? }) => {
        impl $crate::Stateful for $t {
            fn state(&mut self, io: &mut $crate::StateIo) {
                // Not `as`: the byte is the place in this list, whatever the enum's own numbers.
                #[derive(Clone, Copy)]
                #[repr(u8)]
                enum Place { $($v),+ }
                let mut place = match self { $( Self::$v => Place::$v as u8, )+ };
                $crate::Stateful::state(&mut place, io);
                if io.loading() {
                    $( if place == Place::$v as u8 {
                        *self = Self::$v;
                        return;
                    } )+
                    io.fail(concat!("a value is not one of ", stringify!($t)));
                }
            }
        }
    };
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_section_written_before_a_field_was_added_still_loads() {
        let mut old = StateIo::save();
        old.section(*b"TEST", 1, |io, _| {
            let mut a = 5u8;
            a.state(io);
        });
        let mut io = StateIo::load(old.into_bytes());
        let (mut a, mut b) = (0u8, 9u8);
        io.section(*b"TEST", 1, |io, _| {
            a.state(io);
            if io.has_more() {
                b.state(io);
            }
        });
        assert_eq!((a, b, io.failed()), (5, 9, None));
        assert!(StateIo::save().has_more());
    }
    use super::*;

    #[derive(Debug, Default, PartialEq)]
    struct Inner {
        a: u32,
        name: String,
        kept: u8,
    }
    state_fields!(Inner { a, name });

    #[derive(Debug, Default, PartialEq)]
    struct Outer {
        flag: bool,
        list: Vec<Inner>,
        queue: VecDeque<(u32, u64)>,
        maybe: Option<i16>,
        table: [u16; 3],
        n: usize,
        x: f32,
    }
    state_fields!(Outer { flag, list, queue, maybe, table, n, x });

    fn sample() -> Outer {
        Outer {
            flag: true,
            list: vec![
                Inner { a: 7, name: "one".into(), kept: 1 },
                Inner { a: 9, name: String::new(), kept: 2 },
            ],
            queue: VecDeque::from([(1, 2), (3, 4)]),
            maybe: Some(-5),
            table: [1, 2, 3],
            n: 123_456,
            x: 1.5,
        }
    }

    #[test]
    fn an_array_of_bytes_is_saved_as_its_bytes_one_at_a_time_are() {
        let mut array = [3u8, 1, 4, 1, 5];
        let one_at_a_time = |mut io: StateIo, array: &mut [u8; 5]| {
            array.iter_mut().for_each(|byte| io.io(byte));
            io
        };
        // What was in the memory before is not in what is saved.
        let mut io = StateIo::save_into(vec![9; 20]);
        io.io(&mut array);
        let bytes = io.into_bytes();
        assert_eq!(bytes, array);
        assert_eq!(bytes, one_at_a_time(StateIo::save(), &mut array).into_bytes());

        let mut probe = StateIo::probe();
        probe.io(&mut array);
        assert_eq!(probe.shape(), one_at_a_time(StateIo::probe(), &mut array).shape());

        let mut loaded = [0; 5];
        let mut io = StateIo::load(bytes.clone());
        io.io(&mut loaded);
        assert!(io.failed().is_none() && loaded == array);
        let mut io = StateIo::load(bytes[..4].to_vec());
        io.io(&mut loaded);
        assert!(io.failed().is_some(), "a state that ends early");
    }

    #[test]
    fn what_is_saved_loads_back_equal_and_unnamed_fields_are_left_alone() {
        let mut io = StateIo::save();
        io.section(*b"TEST", 2, |io, _| io.io(&mut sample()));
        let bytes = io.into_bytes();
        assert_eq!(check(&bytes).unwrap(), vec![*b"TEST"]);

        let mut io = StateIo::load(bytes);
        let mut back = Outer::default();
        let mut seen = 0;
        io.section(*b"TEST", 3, |io, v| {
            seen = v;
            io.io(&mut back);
        });
        assert_eq!(io.failed(), None);
        assert_eq!(seen, 2, "the body is told the version that wrote the section");
        let mut want = sample();
        for i in &mut want.list {
            i.kept = 0; // not state: a loaded value keeps what it had (the default here)
        }
        assert_eq!(back, want);
    }

    #[test]
    fn a_section_s_unread_tail_is_skipped_and_the_next_one_is_found() {
        let mut io = StateIo::save();
        io.section(*b"AAAA", 1, |io, _| io.io(&mut (1u32, 2u32, 3u32)));
        io.section(*b"BBBB", 1, |io, _| io.io(&mut 9u8));
        let mut io = StateIo::load(io.into_bytes());
        let (mut a, mut b) = (0u32, 0u8);
        io.section(*b"AAAA", 1, |io, _| io.io(&mut a));
        io.section(*b"BBBB", 1, |io, _| io.io(&mut b));
        assert_eq!((a, b, io.failed()), (1, 9, None));
    }

    #[test]
    fn a_wrong_tag_a_newer_version_and_a_short_stream_fail_without_panicking() {
        let mut io = StateIo::save();
        io.section(*b"AAAA", 2, |io, _| io.io(&mut vec![1u64, 2, 3]));
        let bytes = io.into_bytes();

        let mut io = StateIo::load(bytes.clone());
        io.section(*b"BBBB", 2, |_, _| panic!("the body of a wrong section must not run"));
        assert!(io.failed().unwrap().contains("AAAA found"));

        let mut io = StateIo::load(bytes.clone());
        io.section(*b"AAAA", 1, |_, _| panic!("nor a newer one's"));
        assert!(io.failed().unwrap().contains("version 2"));

        let cut = bytes[..bytes.len() - 5].to_vec();
        assert!(check(&cut).is_err());
        let mut io = StateIo::load(cut);
        io.section(*b"AAAA", 2, |_, _| panic!("nor a cut one's"));
        assert!(io.failed().is_some());

        // Inside a section, reading past its end fails and yields zeroes.
        let mut io = StateIo::load(bytes);
        let mut v = (Vec::<u64>::new(), 0xFFu8);
        io.section(*b"AAAA", 2, |io, _| io.io(&mut v));
        assert_eq!(v.0, [1, 2, 3]);
        assert_eq!(v.1, 0);
        assert!(io.failed().is_some());
    }

    #[test]
    fn a_probe_sees_the_layout_and_not_the_values() {
        let shape = |mut v: Outer| {
            let mut io = StateIo::probe();
            io.section(*b"TEST", 2, |io, _| io.io(&mut v));
            assert!(io.failed().is_none());
            (io.shape().to_owned(), io.shape_hash())
        };
        let (full, empty) = (shape(sample()), shape(Outer::default()));
        assert_eq!(full, empty, "the values and the lengths do not matter");
        assert_eq!(full.0, "TESTv2{1,seq(4,blob,)seq(4,8,)opt(2,)2,2,2,8,4,}");

        // A field more is another shape.
        #[derive(Default)]
        struct Wider {
            a: u32,
            b: u8,
        }
        state_fields!(Wider { a, b });
        let mut io = StateIo::probe();
        io.io(&mut Wider::default());
        let mut narrow = StateIo::probe();
        narrow.io(&mut 0u32);
        assert_ne!(io.shape_hash(), narrow.shape_hash());
    }

    #[test]
    fn a_length_larger_than_the_stream_does_not_allocate_it() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        let mut io = StateIo::load(bytes);
        let mut v: Vec<u32> = Vec::new();
        io.io(&mut v);
        assert!(v.is_empty() && io.failed().is_some());
    }

    #[test]
    fn a_file_is_taken_only_by_its_own_emulator_and_game_and_only_when_it_is_whole() {
        let state = [1, 2, 3, 4, 5];
        let file = pack("emu", "game", &state);
        assert_eq!(unpack(&file, "emu", "game").unwrap(), state);
        assert!(unpack(&file, "other", "game").unwrap_err().contains("emu's"));
        assert!(unpack(&file, "emu", "other").unwrap_err().contains("another game's"));
        for length in 0..file.len() {
            assert!(unpack(&file[..length], "emu", "game").is_err(), "{length}");
        }
        for at in 0..file.len() {
            let mut damaged = file.clone();
            damaged[at] ^= 0x40;
            assert!(unpack(&damaged, "emu", "game").is_err(), "{at}");
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Mode {
        Read = 7,
        Write = 3,
    }
    crate::state_enum!(Mode { Read, Write });

    #[derive(Debug, PartialEq)]
    struct Port {
        mode: Mode,
        address: u16,
        table: u8,
    }
    crate::state_struct!(Port { mode, address } skip { table });

    #[test]
    fn a_struct_saves_its_fields_and_keeps_those_that_are_skipped() {
        let mut io = StateIo::save();
        Port { mode: Mode::Write, address: 0x1234, table: 1 }.state(&mut io);
        let bytes = io.into_bytes();
        // The place in the list, and not the enum's own number.
        assert_eq!(bytes, [1, 0x34, 0x12]);
        let mut port = Port { mode: Mode::Read, address: 0, table: 2 };
        let mut io = StateIo::load(bytes);
        port.state(&mut io);
        assert_eq!(io.failed(), None);
        assert_eq!(port, Port { mode: Mode::Write, address: 0x1234, table: 2 });
    }

    #[test]
    fn a_byte_that_is_no_variant_fails_and_changes_nothing() {
        // 3 and 7 are the enum's own numbers, and are not places in the list.
        for byte in [2, 3, 7, 255] {
            let mut mode = Mode::Read;
            let mut io = StateIo::load(vec![byte]);
            mode.state(&mut io);
            assert_eq!((mode, io.failed()), (Mode::Read, Some("a value is not one of Mode")));
        }
    }

    #[test]
    fn peek_and_skip_section_advance_cleanly_to_following_sections() {
        let mut io = StateIo::save();
        io.section(*b"ALT ", 2, |io, _| {
            let mut payload = [0xAAu8; 19];
            io.bytes(&mut payload);
        });
        io.section(*b"TAIL", 1, |io, _| {
            let mut v = 0x1234_5678u32;
            v.state(io);
        });
        let bytes = io.into_bytes();

        let mut io = StateIo::load(bytes);
        assert_eq!(io.peek_section(), Some(*b"ALT "));
        io.skip_section();
        assert_eq!(io.failed(), None);
        assert_eq!(io.peek_section(), Some(*b"TAIL"));
        let mut tail = 0u32;
        io.section(*b"TAIL", 1, |io, _| tail.state(io));
        assert_eq!(io.failed(), None);
        assert_eq!(tail, 0x1234_5678);
        assert_eq!(io.peek_section(), None);
    }
}
