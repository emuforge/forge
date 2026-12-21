//! **Playing a game that runs on a server**, the same in the app and in the page.
//!
//! Three sockets carry it. The stream's ([`selkies`], Selkies' WebSockets stream) brings the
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
#[cfg(feature = "native")]
pub mod native;
pub mod room;
#[cfg(target_family = "wasm")]
pub mod wasm;

pub mod caps;
pub mod codecs;
pub mod selkies;
pub use selkies::wire::{Codec, VideoHeader};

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

/// **The codec string a WebCodecs decoder is configured with**, from a key frame and its coded
/// size ([`codecs`]). `None` for H.264 without a sequence parameter set.
#[must_use]
pub fn codec_string(codec: Codec, key: &[u8], width: u32, height: u32) -> Option<String> {
    codecs::codec_string(codec, key, width, height)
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
        assert_eq!(codec_string(Codec::H264, &key, 1280, 720).as_deref(), Some("avc1.640C2A"));
        assert_eq!(codec_string(Codec::H264, &[0, 0, 0, 1, 0x41, 0x9a], 1280, 720), None);
    }
}
