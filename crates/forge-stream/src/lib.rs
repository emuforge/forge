//! **Playing a game that runs on a server**, the same in the app and in the page.
//!
//! Three sockets carry it. The stream's ([`selkies_client`], Selkies' WebSockets stream) brings the
//! picture and the sound; the game's ([`game`]) takes the buttons and the menu's calls; the
//! room's ([`room`]) has the people around the game. Everything that decides what is sent and
//! what is made of what comes is here, as state machines without sockets or threads, and every
//! front end runs the same code. What differs from one platform to another plugs in around it:
//! the sockets, the video decoder (WebCodecs in a page, the GPU's or [`native`]'s on the CPU in
//! the app), the sound, and the screen.
//!
//! A page runs it from a worker of its own, through the module's exports ([`wasm`]): the worker
//! has the sockets and the browser's decoders, and hands each message in.

pub mod game;
pub mod room;
#[cfg(feature = "native")]
pub mod native;
#[cfg(target_family = "wasm")]
pub mod wasm;

pub use selkies_client;
pub use selkies_client::wire::{Codec, VideoHeader};

/// The NAL units of an Annex B stream, each without its start code.
pub fn nal_units(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 2 < bytes.len() {
        if bytes[at] == 0 && bytes[at + 1] == 0 && bytes[at + 2] == 1 {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let ends: Vec<usize> = starts.iter().skip(1).map(|&s| s - 3).chain([bytes.len()]).collect();
    starts.into_iter().zip(ends).filter_map(move |(start, mut end)| {
        while end > start && bytes[end - 1] == 0 {
            end -= 1;
        }
        (end > start).then(|| &bytes[start..end])
    })
}

/// **The codec string a WebCodecs decoder is configured with**, read from a key frame's own
/// parameter sets where the codec has them, so that it always matches the stream: `avc1.PPCCLL`
/// from an H.264 sequence parameter set. `None` where the frame does not say (a delta frame, or
/// a codec whose string this does not read).
#[must_use]
pub fn codec_string(codec: Codec, data: &[u8]) -> Option<String> {
    match codec {
        Codec::H264 => nal_units(data)
            .find(|nal| nal.len() >= 4 && nal[0] & 0x80 == 0 && nal[0] & 0x1f == 7)
            .map(|sps| format!("avc1.{:02X}{:02X}{:02X}", sps[1], sps[2], sps[3])),
        Codec::Vp8 => Some("vp8".to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_units_split_on_both_lengths_of_start_code() {
        let bytes = [0, 0, 0, 1, 0x67, 0x64, 0x0c, 0x2a, 0, 0, 1, 0x68, 0xee, 0, 0, 0, 1, 0x65, 1];
        let units: Vec<&[u8]> = nal_units(&bytes).collect();
        assert_eq!(units, [&[0x67, 0x64, 0x0c, 0x2a][..], &[0x68, 0xee][..], &[0x65, 1][..]]);
    }

    #[test]
    fn an_h264_key_frame_names_its_profile_and_level() {
        let key = [0, 0, 0, 1, 0x67, 0x64, 0x0c, 0x2a, 0xac, 0, 0, 0, 1, 0x65, 0x88];
        assert_eq!(codec_string(Codec::H264, &key).as_deref(), Some("avc1.640C2A"));
        assert_eq!(codec_string(Codec::H264, &[0, 0, 0, 1, 0x41, 0x9a]), None);
    }
}
