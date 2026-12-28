//! **The module's exports for a page**, which imports nothing: a worker of the page has the
//! sockets and the browser's decoders, hands in what comes, and takes out what to do.
//!
//! The worker calls in ([`fs_opened`], [`fs_binary`], [`fs_text`], [`fs_poll`], [`fs_input`]) and
//! then takes the items that the call left, one at a time ([`fs_next`]): a text for the stream's
//! socket, a text for the game's, a video frame, Opus packets, a reset. The item's bytes are at
//! [`fs_data_ptr`] for [`fs_data_len`] bytes, in the module's memory, until the next call; a
//! video frame's header is read with the `fs_video_*` calls. Bytes the worker hands in are put
//! where [`fs_alloc`] says first.

use std::cell::RefCell;
use std::collections::VecDeque;

use crate::selkies::{Client, Event};

use crate::game::ToGame;

/// What an item is, as [`fs_next`] gives it.
#[repr(u32)]
enum Kind {
    None = 0,
    MediaText = 1,
    Video = 2,
    Audio = 3,
    Reset = 4,
    GameText = 5,
    Quiet = 6,
}

enum Item {
    MediaText(String),
    GameText(String),
    Video(crate::selkies::VideoFrame, Option<String>),
    Audio(Vec<u8>),
    Reset,
    Quiet,
}

#[derive(Default)]
struct State {
    client: Client,
    items: VecDeque<Item>,
    current: Option<Item>,
    inbox: Vec<u8>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<T>(run: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|state| run(&mut state.borrow_mut()))
}

impl State {
    fn take(&mut self, event: Option<Event>) {
        let item = match event {
            Some(Event::Video(frame)) => {
                let codec = frame
                    .header
                    .key
                    .then(|| {
                        let (codec, width, height) = (
                            frame.header.codec,
                            u32::from(frame.header.width),
                            u32::from(frame.header.height),
                        );
                        crate::codec_string(codec, frame.data(), width, height)
                    })
                    .flatten();
                Item::Video(frame, codec)
            }
            Some(Event::Audio(packets)) => {
                self.items.extend(packets.into_iter().map(Item::Audio));
                return;
            }
            Some(Event::Reset) => Item::Reset,
            Some(Event::Quiet) => Item::Quiet,
            Some(Event::Text(_)) | None => return,
        };
        self.items.push_back(item);
    }

    fn texts(&mut self, texts: Vec<String>) {
        self.items.extend(texts.into_iter().map(Item::MediaText));
    }
}

/// Room for `len` bytes that the worker writes the next message into; give the same `len` to
/// [`fs_binary`] or [`fs_text`].
#[unsafe(no_mangle)]
pub extern "C" fn fs_alloc(len: usize) -> *mut u8 {
    with(|state| {
        state.inbox.clear();
        state.inbox.resize(len, 0);
        state.inbox.as_mut_ptr()
    })
}

/// The stream's socket opened: its handshake is queued.
#[unsafe(no_mangle)]
pub extern "C" fn fs_opened() {
    with(|state| {
        state.items.clear();
        let texts = state.client.opened();
        state.texts(texts);
    });
}

/// A binary message of the stream's socket, written at [`fs_alloc`], at `now_ms` since the epoch.
#[unsafe(no_mangle)]
pub extern "C" fn fs_binary(len: usize, now_ms: f64) {
    with(|state| {
        let mut message = std::mem::take(&mut state.inbox);
        message.truncate(len);
        let event = state.client.binary(message, now_ms);
        state.take(event);
    });
}

/// A text message of the stream's socket, written at [`fs_alloc`] as UTF-8.
#[unsafe(no_mangle)]
pub extern "C" fn fs_text(len: usize) {
    with(|state| {
        let text = String::from_utf8_lossy(&state.inbox[..len.min(state.inbox.len())]).into_owned();
        let event = state.client.text(&text);
        state.take(event);
        let replies = state.client.take_outbox();
        state.texts(replies);
    });
}

/// The timer: the acks that are due, and what was asked for.
#[unsafe(no_mangle)]
pub extern "C" fn fs_poll(now_ms: f64) {
    with(|state| {
        let texts = state.client.poll(now_ms);
        state.texts(texts);
    });
}

/// The decoder could not decode frame `id`.
#[unsafe(no_mangle)]
pub extern "C" fn fs_lost(id: u32) {
    with(|state| state.client.lost_frame(id as u16));
}

/// The decoder starts over: it waits for a key frame, which is asked for.
#[unsafe(no_mangle)]
pub extern "C" fn fs_need_key(now_ms: f64) {
    with(|state| state.client.need_keyframe(now_ms));
}

/// What a controller holds, for the game ([`ToGame::input`]).
#[unsafe(no_mangle)]
pub extern "C" fn fs_input(
    player: u32,
    buttons: u32,
    axis0: i32,
    axis1: i32,
    axis2: i32,
    axis3: i32,
    left: f32,
    right: f32,
) {
    let clamp = |axis: i32| axis.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let axes = [clamp(axis0), clamp(axis1), clamp(axis2), clamp(axis3)];
    let message = ToGame::input(player as usize, buttons, axes, [left, right]);
    with(|state| state.items.push_back(Item::GameText(message.to_text())));
}

/// Takes the next item, and says what it is: 0 none, 1 a text for the stream's socket, 2 a video
/// frame, 3 an Opus packet, 4 a reset, 5 a text for the game's socket, 6 silence.
#[unsafe(no_mangle)]
pub extern "C" fn fs_next() -> u32 {
    with(|state| {
        state.current = state.items.pop_front();
        (match &state.current {
            None => Kind::None,
            Some(Item::MediaText(_)) => Kind::MediaText,
            Some(Item::GameText(_)) => Kind::GameText,
            Some(Item::Video(..)) => Kind::Video,
            Some(Item::Audio(_)) => Kind::Audio,
            Some(Item::Reset) => Kind::Reset,
            Some(Item::Quiet) => Kind::Quiet,
        }) as u32
    })
}

fn data(state: &State) -> &[u8] {
    match &state.current {
        Some(Item::MediaText(text) | Item::GameText(text)) => text.as_bytes(),
        Some(Item::Video(frame, _)) => frame.data(),
        Some(Item::Audio(packet)) => packet,
        _ => &[],
    }
}

/// Where the item's bytes are: a text's UTF-8, a frame's coded data, a packet.
#[unsafe(no_mangle)]
pub extern "C" fn fs_data_ptr() -> *const u8 {
    with(|state| data(state).as_ptr())
}

/// How many bytes the item has.
#[unsafe(no_mangle)]
pub extern "C" fn fs_data_len() -> usize {
    with(|state| data(state).len())
}

fn header() -> Option<crate::selkies::wire::VideoHeader> {
    with(|state| match &state.current {
        Some(Item::Video(frame, _)) => Some(frame.header),
        _ => None,
    })
}

/// Whether the video frame is a key frame.
#[unsafe(no_mangle)]
pub extern "C" fn fs_video_key() -> u32 {
    header().is_some_and(|h| h.key).into()
}

/// The video frame's id.
#[unsafe(no_mangle)]
pub extern "C" fn fs_video_id() -> u32 {
    header().map_or(0, |h| u32::from(h.id))
}

/// The video frame's coded size, as `width << 16 | height`.
#[unsafe(no_mangle)]
pub extern "C" fn fs_video_size() -> u32 {
    header().map_or(0, |h| u32::from(h.width) << 16 | u32::from(h.height))
}

/// The codec string of a key frame, at [`fs_codec_ptr`], for [`fs_codec_len`] bytes: empty where
/// the frame does not say.
#[unsafe(no_mangle)]
pub extern "C" fn fs_codec_len() -> usize {
    with(|state| match &state.current {
        Some(Item::Video(_, Some(codec))) => codec.len(),
        _ => 0,
    })
}

/// Where the codec string is.
#[unsafe(no_mangle)]
pub extern "C" fn fs_codec_ptr() -> *const u8 {
    with(|state| match &state.current {
        Some(Item::Video(_, Some(codec))) => codec.as_ptr(),
        _ => std::ptr::null(),
    })
}

/// What the client counted, as JSON at [`fs_data_ptr`]: the next [`fs_next`] replaces it.
#[unsafe(no_mangle)]
pub extern "C" fn fs_stats() -> usize {
    with(|state| {
        let stats = state.client.stats();
        let text = format!(
            r#"{{"frames":{},"dropped":{},"bytes":{},"width":{},"height":{}}}"#,
            stats.frames, stats.dropped, stats.received_bytes, stats.size.0, stats.size.1
        );
        let len = text.len();
        state.current = Some(Item::MediaText(text));
        len
    })
}
