/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

//! The receiving side of the Selkies WebSockets stream, for a player that is not the web core: a
//! native app, or a page whose own WebAssembly plays the stream. It speaks the protocol of the
//! Selkies that emuserver's session is built with (its `deps.txt`), as Selkies' web core does.
//!
//! [`Client`] is a state machine with no socket, no clock, and no thread of its own. Its owner
//! reads the socket and hands each message in ([`Client::binary`], [`Client::text`]), sends what
//! the client returns, and calls [`Client::poll`] on a timer, with the time each time. What comes
//! out is the stream as a player takes it ([`Event`]): a frame for the video decoder with its
//! header read, the audio's Opus packets each once, and a reset. The decoders, the screen, the
//! speakers, and the socket stay the player's own, so the same client serves a decoder on the GPU
//! and a browser's WebCodecs alike.
//!
//! A client joins as a shared viewer would: it sends no `SETTINGS`, so the stream's size, codec
//! and rate stay what the application serving it set, and any number of clients take the one
//! encode. What it advertises at open is what it handles: page-level RTT pings (`_ping,1`),
//! pieces (`_frag,1`), which it joins back ([`wire::Joiner`]), and padding (`_pad,1`), which it
//! drops. It answers `_ping,<n>` with `_pong,<n>` immediately so reverse proxies terminating
//! WebSockets do not distort Selkies' RTT floor. It acks the newest frame it received every
//! [`ACK_INTERVAL_MS`] while frames arrive, and once a stream has been still for
//! [`ACK_HEARTBEAT_MS`] only every [`ACK_HEARTBEAT_MS`], as the liveness signal a still stream
//! otherwise lacks, as the web core does. A delta frame before
//! the first key frame, or after a reset, is dropped and a key frame asked for, at most once per
//! [`KEYFRAME_RETRY_MS`]; a frame the decoder could not decode is named to the server
//! ([`Client::lost_frame`]), which predicts past it.

pub mod wire;

use wire::{AudioDedup, AudioFrame, Joiner, Piece, VideoHeader};

/// How often the newest frame received is acked.
pub const ACK_INTERVAL_MS: f64 = 50.0;
/// How often an unchanged ack is repeated.
pub const ACK_HEARTBEAT_MS: f64 = 1000.0;
/// How long a key frame asked for is waited for before it is asked for again.
pub const KEYFRAME_RETRY_MS: f64 = 500.0;

/// A video frame to decode.
#[derive(Debug)]
pub struct VideoFrame {
    /// Its header.
    pub header: VideoHeader,
    /// The whole message, header included; the coded data starts at
    /// [`wire::VIDEO_HEADER_LEN`] ([`VideoFrame::data`]).
    pub message: Vec<u8>,
}

impl VideoFrame {
    /// The coded data: Annex B for H.264 and H.265.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.message[wire::VIDEO_HEADER_LEN..]
    }
}

/// What the stream gives the player.
#[derive(Debug)]
pub enum Event {
    /// A frame for the video decoder.
    Video(VideoFrame),
    /// Opus packets for the audio decoder, oldest first, each given once.
    Audio(Vec<Vec<u8>>),
    /// The server's silence gate closed: no audio follows until it opens.
    Quiet,
    /// The server restarted its pipeline: the decoders start over from the next key frame.
    Reset,
    /// A control message the client does not act on, for the player to read if it wants.
    Text(String),
}

/// What the client counted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    /// Video frames handed to the decoder.
    pub frames: u64,
    /// Video frames dropped while a key frame was waited for.
    pub dropped: u64,
    /// Bytes of every binary message received.
    pub received_bytes: u64,
    /// The newest frame's coded size.
    pub size: (u16, u16),
}

/// The receiving side of one stream socket ([module docs](crate)).
#[derive(Debug, Default)]
pub struct Client {
    joiner: Joiner,
    audio: AudioDedup,
    keyed: bool,
    keyframe_asked_at: Option<f64>,
    last_id: Option<u16>,
    last_at: f64,
    acked_id: Option<u16>,
    acked_at: f64,
    next_ack: f64,
    outbox: Vec<String>,
    stats: Stats,
}

impl Client {
    /// A client for a socket that is about to open.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The messages to send once the socket opened, in order.
    #[must_use]
    pub fn opened(&mut self) -> Vec<String> {
        *self = Self::default();
        ["_ping,1", "_pad,1", "_frag,1", "START_VIDEO", "START_AUDIO"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Takes one binary message, at `now_ms` on the player's clock in milliseconds since the Unix
    /// epoch, and returns what it carried for the player.
    pub fn binary(&mut self, message: Vec<u8>, now_ms: f64) -> Option<Event> {
        self.stats.received_bytes += message.len() as u64;
        self.read(message, now_ms)
    }

    fn read(&mut self, message: Vec<u8>, now_ms: f64) -> Option<Event> {
        match *message.first()? {
            wire::OPCODE_PIECE => {
                let whole = self.joiner.push(Piece::parse(&message)?)?;
                self.read(whole, now_ms)
            }
            wire::OPCODE_VIDEO => self.video(message, now_ms),
            wire::OPCODE_AUDIO => {
                let frame = AudioFrame::parse(&message)?;
                let packets = self.audio.fresh(&frame);
                if packets.is_empty() {
                    return frame.quiet.then_some(Event::Quiet);
                }
                Some(Event::Audio(packets.into_iter().map(<[u8]>::to_vec).collect()))
            }
            _ => None,
        }
    }

    fn video(&mut self, message: Vec<u8>, now_ms: f64) -> Option<Event> {
        let header = VideoHeader::parse(&message)?;
        self.last_id = Some(header.id);
        self.last_at = now_ms;
        if header.key {
            self.keyed = true;
            self.keyframe_asked_at = None;
        } else if !self.keyed {
            self.stats.dropped += 1;
            self.ask_keyframe(now_ms);
            return None;
        }
        self.stats.frames += 1;
        self.stats.size = (header.width, header.height);
        Some(Event::Video(VideoFrame { header, message }))
    }

    /// Takes one text message, and returns what it means for the player.
    pub fn text(&mut self, message: &str) -> Option<Event> {
        if let Some(id) = message.strip_prefix("_ping,") {
            self.outbox.push(format!("_pong,{id}"));
            return None;
        }
        if message.starts_with("PIPELINE_RESETTING") {
            self.keyed = false;
            self.joiner.reset();
            self.audio.reset();
            return Some(Event::Reset);
        }
        if message.starts_with("_sent,") {
            return None;
        }
        Some(Event::Text(message.to_owned()))
    }

    /// Drains immediate control replies queued by [`Client::text`], [`Client::lost_frame`], or
    /// [`Client::need_keyframe`] without advancing the periodic ACK timer.
    pub fn take_outbox(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbox)
    }

    /// The decoder could not decode the frame `id`: the server takes it out of the encoder's
    /// references, so the stream predicts past it.
    pub fn lost_frame(&mut self, id: u16) {
        self.outbox.push(format!("LOST_FRAME {id}"));
    }

    /// The decoder has to start over (it was reset, or it failed): the frames up to the next key
    /// frame are dropped, and one is asked for.
    pub fn need_keyframe(&mut self, now_ms: f64) {
        self.keyed = false;
        self.ask_keyframe(now_ms);
    }

    fn ask_keyframe(&mut self, now_ms: f64) {
        if self.keyframe_asked_at.is_some_and(|at| now_ms - at < KEYFRAME_RETRY_MS) {
            return;
        }
        self.keyframe_asked_at = Some(now_ms);
        self.outbox.push("REQUEST_KEYFRAME".to_owned());
    }

    /// What to send now: acks on their cadence, and what the player's calls queued. Call it at
    /// least every [`ACK_INTERVAL_MS`] ([`Client::next_poll`]).
    pub fn poll(&mut self, now_ms: f64) -> Vec<String> {
        let mut out = std::mem::take(&mut self.outbox);
        if now_ms < self.next_ack {
            return out;
        }
        self.next_ack = now_ms + ACK_INTERVAL_MS;
        let Some(id) = self.last_id else {
            return out;
        };
        let unchanged = self.acked_id == Some(id);
        let still = now_ms - self.last_at >= ACK_HEARTBEAT_MS;
        if unchanged && still && now_ms - self.acked_at < ACK_HEARTBEAT_MS {
            return out;
        }
        let held = (now_ms - self.last_at).max(0.0).round();
        out.push(format!("CLIENT_FRAME_ACK {id} {held} {now_ms:.1} {}", self.stats.received_bytes));
        self.acked_id = Some(id);
        self.acked_at = now_ms;
        out
    }

    /// When [`Client::poll`] has something to send next, on the same clock.
    #[must_use]
    pub fn next_poll(&self) -> f64 {
        if self.outbox.is_empty() { self.next_ack } else { 0.0 }
    }

    /// What the client counted.
    #[must_use]
    pub fn stats(&self) -> Stats {
        self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::{OPCODE_AUDIO, OPCODE_PIECE, OPCODE_VIDEO, PIECE_FIRST, PIECE_LAST};

    fn video(type_byte: u8, id: u16) -> Vec<u8> {
        let mut out = vec![OPCODE_VIDEO, type_byte];
        for word in [id, 0, 640, 480, id] {
            out.extend_from_slice(&word.to_be_bytes());
        }
        out.extend_from_slice(&[0, 0, 0, 1, 0x65]);
        out
    }

    #[test]
    fn the_open_handshake_advertises_what_the_client_handles() {
        let sent = Client::new().opened();
        assert_eq!(sent, ["_ping,1", "_pad,1", "_frag,1", "START_VIDEO", "START_AUDIO"]);
    }

    #[test]
    fn a_ping_is_answered_at_once_with_a_pong() {
        let mut client = Client::new();
        assert!(client.text("_ping,42").is_none());
        assert_eq!(client.next_poll(), 0.0);
        assert_eq!(client.take_outbox(), ["_pong,42"]);
        assert!(client.text("_ping,99").is_none());
        assert_eq!(client.poll(0.0), ["_pong,99"]);
    }

    #[test]
    fn delta_frames_before_the_first_key_frame_ask_for_one_once() {
        let mut client = Client::new();
        assert!(client.binary(video(0x10, 1), 0.0).is_none());
        assert!(client.binary(video(0x10, 2), 10.0).is_none());
        assert_eq!(client.poll(10.0)[0], "REQUEST_KEYFRAME");
        assert!(client.poll(20.0).iter().all(|m| m != "REQUEST_KEYFRAME"));
        let Some(Event::Video(frame)) = client.binary(video(0x11, 3), 30.0) else {
            panic!("a key frame goes to the decoder");
        };
        assert!(frame.header.key);
        assert_eq!(frame.data(), &[0, 0, 0, 1, 0x65]);
        assert!(matches!(client.binary(video(0x10, 4), 40.0), Some(Event::Video(_))));
        assert_eq!(client.stats().dropped, 2);
        assert_eq!(client.stats().frames, 2);
    }

    #[test]
    fn a_reset_waits_for_the_next_key_frame() {
        let mut client = Client::new();
        client.binary(video(0x11, 1), 0.0);
        assert!(matches!(client.text("PIPELINE_RESETTING primary"), Some(Event::Reset)));
        assert!(client.binary(video(0x10, 2), 10.0).is_none());
        assert!(matches!(client.binary(video(0x11, 3), 20.0), Some(Event::Video(_))));
    }

    #[test]
    fn a_frame_cut_in_pieces_is_decoded_whole() {
        let mut client = Client::new();
        let whole = video(0x11, 9);
        let (head, tail) = whole.split_at(7);
        let mut first = vec![OPCODE_PIECE, PIECE_FIRST];
        first.extend_from_slice(head);
        let mut last = vec![OPCODE_PIECE, PIECE_LAST];
        last.extend_from_slice(tail);
        assert!(client.binary(first, 0.0).is_none());
        let Some(Event::Video(frame)) = client.binary(last, 1.0) else {
            panic!("the joined frame goes to the decoder");
        };
        assert_eq!(frame.header.id, 9);
        assert_eq!(frame.message, whole);
    }

    #[test]
    fn acks_follow_the_newest_frame_and_beat_while_the_stream_is_still() {
        let mut client = Client::new();
        client.binary(video(0x11, 7), 0.0);
        let first = client.poll(0.0);
        assert!(first[0].starts_with("CLIENT_FRAME_ACK 7 0 0.0 "));
        assert!(client.poll(20.0).is_empty(), "acks keep their cadence");
        client.binary(video(0x10, 8), 100.0);
        assert!(client.poll(120.0)[0].starts_with("CLIENT_FRAME_ACK 8 20 120.0 "));
        assert_eq!(client.poll(1050.0).len(), 1, "a recent frame is acked every tick");
        assert!(client.poll(1150.0).is_empty(), "a still stream waits for the heartbeat");
        assert!(client.poll(2100.0)[0].starts_with("CLIENT_FRAME_ACK 8 2000 2100.0 "));
    }

    #[test]
    fn a_lost_frame_is_named_to_the_server() {
        let mut client = Client::new();
        client.lost_frame(42);
        assert_eq!(client.next_poll(), 0.0);
        assert_eq!(client.poll(0.0), ["LOST_FRAME 42"]);
    }

    #[test]
    fn audio_packets_reach_the_player() {
        let mut client = Client::new();
        let Some(Event::Audio(packets)) = client.binary(vec![OPCODE_AUDIO, 0, 1, 2], 0.0) else {
            panic!("an audio frame gives its packet");
        };
        assert_eq!(packets, [vec![1, 2]]);
        assert!(matches!(
            client.binary(vec![OPCODE_AUDIO, wire::AUDIO_QUIET], 0.0),
            Some(Event::Quiet)
        ));
    }
}
