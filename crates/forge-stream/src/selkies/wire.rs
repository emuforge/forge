/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

//! The binary frames of the WebSockets stream, as both ends read them.
//!
//! A binary frame is typed by its first byte. From the server: `0x01` Opus audio in pcmflux's
//! framing ([`AudioFrame`]), `0x03` a JPEG stripe, `0x04` a full video frame ([`VideoHeader`]),
//! `0x05` gzip-wrapped control text, `0x07` padding, `0x08` a still screen's exact pixels, and
//! `0x09` a piece of a larger message ([`Piece`]). From the client: `0x02` microphone Opus, `0x06`
//! a webcam frame, and `0x05` gzip-wrapped control text. Every number is big-endian. The server
//! writes these frames from the constants here, so the two ends cannot disagree on them.

/// Opus audio, from the server.
pub const OPCODE_AUDIO: u8 = 0x01;
/// A microphone's Opus packet, from a client.
pub const OPCODE_MIC: u8 = 0x02;
/// A JPEG stripe, from the server.
pub const OPCODE_JPEG: u8 = 0x03;
/// A full video frame, from the server.
pub const OPCODE_VIDEO: u8 = 0x04;
/// Gzip-wrapped control text, either way, once `_gz,1` was exchanged.
pub const OPCODE_GZIP: u8 = 0x05;
/// A webcam frame, from a client.
pub const OPCODE_WEBCAM: u8 = 0x06;
/// Padding a client that sent `_pad,1` drops unread.
pub const OPCODE_PADDING: u8 = 0x07;
/// A still screen's exact pixels, toward a client that sent `_still,1`.
pub const OPCODE_STILL: u8 = 0x08;
/// A piece of a larger message, toward a client that sent `_frag,1`.
pub const OPCODE_PIECE: u8 = 0x09;

/// A piece's flag: the first piece of its message.
pub const PIECE_FIRST: u8 = 0x02;
/// A piece's flag: the piece that completes its message.
pub const PIECE_LAST: u8 = 0x01;
/// A piece's flag: a paced path takes long enough to carry its frame that the audio starves.
pub const PIECE_STARVES: u8 = 0x04;
/// A piece's flag: a paced path takes longer to carry its frame than the player holds.
pub const PIECE_NARROWED: u8 = 0x08;

/// An audio frame's flag bit, beside its count of redundant blocks: the server's silence gate
/// closed, and the frame carries no Opus.
pub const AUDIO_QUIET: u8 = 0x80;

/// Bytes of a `0x04` frame ahead of its coded data.
pub const VIDEO_HEADER_LEN: usize = 12;

/// The codec of a video frame, by the id in the high nibble of its type byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    /// H.264, as Annex B.
    H264,
    /// VP8.
    Vp8,
    /// VP9.
    Vp9,
    /// AV1, as a temporal unit of OBUs.
    Av1,
    /// H.265, as Annex B.
    H265,
}

impl Codec {
    /// The codec a type byte names; an id no codec has reads as H.264, as the web core reads it.
    #[must_use]
    pub fn from_type_byte(byte: u8) -> Self {
        match byte >> 4 {
            2 => Self::Vp8,
            3 => Self::Vp9,
            4 => Self::Av1,
            5 => Self::H265,
            _ => Self::H264,
        }
    }

    /// The codec's name on the wire and in the settings.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Vp8 => "vp8",
            Self::Vp9 => "vp9",
            Self::Av1 => "av1",
            Self::H265 => "h265",
        }
    }
}

/// The header of a `0x04` full video frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoHeader {
    /// The codec it is coded in.
    pub codec: Codec,
    /// Whether a decoder can start from it.
    pub key: bool,
    /// Its id, which wraps at 16 bits.
    pub id: u16,
    /// The first row it covers: 0 for a whole frame.
    pub stripe_y: u16,
    /// Its coded width.
    pub width: u16,
    /// Its coded height.
    pub height: u16,
    /// The frame it predicts from, or its own id where it predicts from nothing or the encoder
    /// does not say.
    pub reference: u16,
}

impl VideoHeader {
    /// Reads the header of a whole `0x04` frame, opcode included.
    ///
    /// Returns `None` for a frame of another kind, or one too short to hold the header.
    #[must_use]
    pub fn parse(frame: &[u8]) -> Option<Self> {
        if frame.len() < VIDEO_HEADER_LEN || frame[0] != OPCODE_VIDEO {
            return None;
        }
        let word = |at: usize| u16::from_be_bytes([frame[at], frame[at + 1]]);
        Some(Self {
            codec: Codec::from_type_byte(frame[1]),
            key: frame[1] & 0x0f == 0x01,
            id: word(2),
            stripe_y: word(4),
            width: word(6),
            height: word(8),
            reference: word(10),
        })
    }
}

/// A `0x09` piece of a larger message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece<'a> {
    /// Its flags ([`PIECE_FIRST`], [`PIECE_LAST`], [`PIECE_STARVES`], [`PIECE_NARROWED`]).
    pub flags: u8,
    /// The next bytes of the message it cuts.
    pub bytes: &'a [u8],
}

impl<'a> Piece<'a> {
    /// Reads a whole `0x09` frame, opcode included; `None` for another kind.
    #[must_use]
    pub fn parse(frame: &'a [u8]) -> Option<Self> {
        if frame.len() < 2 || frame[0] != OPCODE_PIECE {
            return None;
        }
        Some(Self {
            flags: frame[1],
            bytes: &frame[2..],
        })
    }
}

/// Joins `0x09` pieces back into the message they cut.
///
/// A piece that arrives without a first piece before it, or a first piece that arrives while
/// another message is half joined, drops what was being joined: the server never interleaves two
/// cut messages, so either is a message lost to a reconnect.
#[derive(Debug, Default)]
pub struct Joiner {
    message: Vec<u8>,
    joining: bool,
}

impl Joiner {
    /// Takes a piece, and returns the whole message once its last piece arrived.
    pub fn push(&mut self, piece: Piece<'_>) -> Option<Vec<u8>> {
        if piece.flags & PIECE_FIRST != 0 {
            self.message.clear();
            self.joining = true;
        } else if !self.joining {
            return None;
        }
        self.message.extend_from_slice(piece.bytes);
        if piece.flags & PIECE_LAST == 0 {
            return None;
        }
        self.joining = false;
        Some(std::mem::take(&mut self.message))
    }

    /// Drops a message that was being joined.
    pub fn reset(&mut self) {
        self.message.clear();
        self.joining = false;
    }
}

/// A `0x01` audio frame: `[0x01, n_red]` and one Opus packet where `n_red` is 0, else
/// `[0x01, n_red, pts32]`, `n_red` four-byte headers (a byte the reader skips, then 14 bits of the
/// block's offset back from `pts` and 10 bits of its length), one byte of the primary's header,
/// the redundant blocks, oldest first, and the primary packet. [`AUDIO_QUIET`] in `n_red`'s byte
/// marks the server's silence gate closed.
#[derive(Debug, PartialEq, Eq)]
pub struct AudioFrame<'a> {
    /// Whether the silence gate closed: the frame carries no Opus, or its last before silence.
    pub quiet: bool,
    /// The redundant blocks' timestamps and packets, oldest first, then the primary's; a plain
    /// frame's one packet has no timestamp.
    pub packets: Vec<(Option<u32>, &'a [u8])>,
}

impl<'a> AudioFrame<'a> {
    /// Reads a whole `0x01` frame, opcode included.
    ///
    /// Returns `None` for another kind, or one whose declared blocks do not fit it: with
    /// redundancy the primary cannot be found without lengths that can be trusted.
    #[must_use]
    pub fn parse(frame: &'a [u8]) -> Option<Self> {
        if frame.len() < 2 || frame[0] != OPCODE_AUDIO {
            return None;
        }
        let quiet = frame[1] & AUDIO_QUIET != 0;
        let n_red = usize::from(frame[1] & !AUDIO_QUIET);
        if n_red == 0 {
            let opus = &frame[2..];
            let packets = if opus.is_empty() {
                Vec::new()
            } else {
                vec![(None, opus)]
            };
            return Some(Self { quiet, packets });
        }
        let fixed = 6 + n_red * 4 + 1;
        if frame.len() < fixed {
            return None;
        }
        let pts = u32::from_be_bytes([frame[2], frame[3], frame[4], frame[5]]);
        let mut blocks = Vec::with_capacity(n_red + 1);
        let mut at = fixed;
        for header in frame[6..6 + n_red * 4].as_chunks::<4>().0 {
            let field = u32::from_be_bytes([0, header[1], header[2], header[3]]);
            let offset = (field >> 10) & 0x3fff;
            let len = usize::try_from(field & 0x3ff).ok()?;
            let bytes = frame.get(at..at + len)?;
            blocks.push((Some(pts.wrapping_sub(offset)), bytes));
            at += len;
        }
        blocks.push((Some(pts), &frame[at..]));
        Some(Self {
            quiet,
            packets: blocks,
        })
    }
}

/// Whether timestamp `a` is newer than `b` on a 32-bit clock that wraps.
#[must_use]
pub fn audio_ts_newer(a: u32, b: u32) -> bool {
    let ahead = a.wrapping_sub(b);
    ahead != 0 && ahead < 0x8000_0000
}

/// Keeps the packets of a redundant stream that were not played already: each frame repeats the
/// ones before it, and only those newer than the last one kept go on.
#[derive(Debug, Default)]
pub struct AudioDedup {
    last: Option<u32>,
}

impl AudioDedup {
    /// The packets of a frame that are new, oldest first.
    pub fn fresh<'a>(&mut self, frame: &AudioFrame<'a>) -> Vec<&'a [u8]> {
        let Some(&(Some(primary), primary_bytes)) = frame.packets.last() else {
            self.last = None;
            return frame.packets.iter().map(|&(_, bytes)| bytes).collect();
        };
        let Some(last) = self.last else {
            self.last = Some(primary);
            return vec![primary_bytes];
        };
        let mut newest = last;
        let mut out = Vec::new();
        for &(ts, bytes) in &frame.packets {
            if let Some(ts) = ts
                && audio_ts_newer(ts, newest)
            {
                out.push(bytes);
                newest = ts;
            }
        }
        self.last = Some(newest);
        out
    }

    /// Forgets the last packet, as a stream that restarted starts its clock over.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(type_byte: u8, id: u16, reference: u16, data: &[u8]) -> Vec<u8> {
        let mut out = vec![OPCODE_VIDEO, type_byte];
        for word in [id, 0, 1280, 896, reference] {
            out.extend_from_slice(&word.to_be_bytes());
        }
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn a_key_frame_header_reads_as_the_server_writes_it() {
        let frame = video(0x11, 597, 597, &[0, 0, 0, 1, 0x67]);
        let header = VideoHeader::parse(&frame).unwrap();
        assert_eq!(header.codec, Codec::H264);
        assert!(header.key);
        assert_eq!((header.id, header.width, header.height), (597, 1280, 896));
        assert_eq!(header.reference, 597);
        assert!(!VideoHeader::parse(&video(0x10, 598, 597, &[])).unwrap().key);
        assert_eq!(
            VideoHeader::parse(&video(0x51, 1, 1, &[])).unwrap().codec,
            Codec::H265
        );
    }

    #[test]
    fn a_short_or_foreign_frame_has_no_video_header() {
        assert_eq!(VideoHeader::parse(&[OPCODE_VIDEO, 0x11, 0]), None);
        assert_eq!(VideoHeader::parse(&video(0x11, 1, 1, &[])[..11]), None);
        let mut audio = video(0x11, 1, 1, &[]);
        audio[0] = OPCODE_AUDIO;
        assert_eq!(VideoHeader::parse(&audio), None);
    }

    #[test]
    fn pieces_join_into_the_message_they_cut() {
        let mut joiner = Joiner::default();
        assert_eq!(
            joiner.push(Piece {
                flags: PIECE_FIRST,
                bytes: b"ab"
            }),
            None
        );
        assert_eq!(
            joiner.push(Piece {
                flags: PIECE_STARVES,
                bytes: b"cd"
            }),
            None
        );
        assert_eq!(
            joiner.push(Piece {
                flags: PIECE_LAST,
                bytes: b"e"
            }),
            Some(b"abcde".to_vec())
        );
        let whole = joiner.push(Piece {
            flags: PIECE_FIRST | PIECE_LAST,
            bytes: b"x",
        });
        assert_eq!(whole, Some(b"x".to_vec()));
    }

    #[test]
    fn a_piece_without_its_first_is_dropped() {
        let mut joiner = Joiner::default();
        assert_eq!(
            joiner.push(Piece {
                flags: PIECE_LAST,
                bytes: b"tail"
            }),
            None
        );
        assert_eq!(
            joiner.push(Piece {
                flags: PIECE_FIRST,
                bytes: b"a"
            }),
            None
        );
        assert_eq!(
            joiner.push(Piece {
                flags: PIECE_FIRST,
                bytes: b"b"
            }),
            None
        );
        assert_eq!(
            joiner.push(Piece {
                flags: PIECE_LAST,
                bytes: b"c"
            }),
            Some(b"bc".to_vec())
        );
    }

    #[test]
    fn a_plain_audio_frame_carries_one_packet() {
        let frame = AudioFrame::parse(&[OPCODE_AUDIO, 0, 7, 8, 9]).unwrap();
        assert!(!frame.quiet);
        assert_eq!(frame.packets, vec![(None, &[7u8, 8, 9][..])]);
        let quiet = AudioFrame::parse(&[OPCODE_AUDIO, AUDIO_QUIET]).unwrap();
        assert!(quiet.quiet && quiet.packets.is_empty());
    }

    fn red(pts: u32, blocks: &[(u32, &[u8])], primary: &[u8]) -> Vec<u8> {
        let n_red = u8::try_from(blocks.len()).unwrap();
        let mut out = vec![OPCODE_AUDIO, n_red];
        out.extend_from_slice(&pts.to_be_bytes());
        for &(offset, bytes) in blocks {
            let field = (offset << 10) | u32::try_from(bytes.len()).unwrap();
            out.push(0x80 | 111);
            out.extend_from_slice(&field.to_be_bytes()[1..]);
        }
        out.push(111);
        for &(_, bytes) in blocks {
            out.extend_from_slice(bytes);
        }
        out.extend_from_slice(primary);
        out
    }

    #[test]
    fn redundant_audio_yields_each_packet_once() {
        let mut dedup = AudioDedup::default();
        let first = red(1920, &[(960, b"a")], b"b");
        let parsed = AudioFrame::parse(&first).unwrap();
        assert_eq!(parsed.packets.len(), 2);
        assert_eq!(dedup.fresh(&parsed), vec![&b"b"[..]]);
        let next = red(3840, &[(1920, b"b"), (960, b"c")], b"d");
        let parsed = AudioFrame::parse(&next).unwrap();
        assert_eq!(dedup.fresh(&parsed), vec![&b"c"[..], &b"d"[..]]);
    }

    #[test]
    fn redundant_audio_whose_lengths_overrun_it_is_refused() {
        let mut frame = red(1920, &[(960, b"abc")], b"");
        frame.truncate(frame.len() - 2);
        assert_eq!(AudioFrame::parse(&frame), None);
    }

    #[test]
    fn audio_timestamps_compare_across_the_wrap() {
        assert!(audio_ts_newer(5, u32::MAX - 5));
        assert!(!audio_ts_newer(u32::MAX - 5, 5));
        assert!(!audio_ts_newer(9, 9));
    }
}
