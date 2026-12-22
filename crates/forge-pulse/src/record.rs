//! **Recording**: the server's sources, and a microphone's samples from one of them.
//!
//! One thread waits for what the server records, and hands each piece over. The source is the
//! server's default unless one is named; [`sources`] says which there are, and which of them
//! already has the speakers' sound taken out (an echo canceller's).

use std::ffi::CString;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::{self, JoinHandle};

use pulseaudio::protocol::{self, ChannelPosition, Command, Prop};

use crate::{Messages, Server, WAIT, session};

/// What takes the samples, of one channel.
pub trait Take: FnMut(&[i16]) + Send + 'static {}
impl<T: FnMut(&[i16]) + Send + 'static> Take for T {}

/// Something that the server can record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Source {
    /// What the server knows it by.
    pub name: String,
    /// Its name for people.
    pub description: String,
    /// Whether it is the server's default.
    pub default: bool,
    /// Whether an echo canceller gives it: what the speakers play is not in it.
    pub echo_cancelled: bool,
}

/// The microphones that the server has, and not what its outputs play (their monitors).
///
/// # Errors
/// There is no server, or it did not answer.
pub fn sources() -> Result<Vec<Source>, String> {
    let (path, name, cookie) = session()?;
    sources_at(&path, &name, cookie)
}

fn text(name: &CString) -> String {
    name.to_string_lossy().into_owned()
}

fn sources_at(path: &Path, name: &str, cookie: Vec<u8>) -> Result<Vec<Source>, String> {
    let mut server = Server::open_in_time(path, name, cookie)?;
    let _ = server.out.set_read_timeout(Some(WAIT));
    let about: protocol::ServerInfo = server.ask(&Command::GetServerInfo)?;
    let all: protocol::SourceInfoList = server.ask(&Command::GetSourceInfoList)?;
    let default = about.default_source_name;
    Ok(all
        .into_iter()
        .filter(|source| source.monitor_of_sink_index.is_none())
        .map(|source| {
            let name = text(&source.name);
            let plain = name.to_ascii_lowercase().replace(['-', '_', '.', ' '], "");
            Source {
                echo_cancelled: plain.contains("echocancel"),
                default: default.as_ref() == Some(&source.name),
                description: source.description.as_ref().map_or_else(|| name.clone(), text),
                name,
            }
        })
        .collect())
}

/// Hands over what is recorded until the server is gone or closes the stream.
fn record<R: Read>(
    mut messages: Messages<R>,
    (version, channel): (u16, u32),
    mut take: impl Take,
) -> Result<(), String> {
    let mut samples = Vec::new();
    loop {
        if !messages.wait()? {
            // The connection has one stream only, so all of its sound is that one's.
            samples.clear();
            samples.extend(
                messages.data.as_chunks::<2>().0.iter().map(|&pair| i16::from_le_bytes(pair)),
            );
            if !samples.is_empty() {
                take(&samples);
            }
            continue;
        }
        match Command::read_tag_prefixed(&mut messages.data.as_slice(), version) {
            Ok((_, Command::RecordStreamKilled(killed))) if killed == channel => {
                return Err("the server closed the stream".to_owned());
            }
            Ok((_, Command::Error(e))) => log::warn!(target: "audio", "PulseAudio: {e}"),
            Ok(_) => {}
            Err(e) => log::warn!(target: "audio", "PulseAudio: a message that is not known: {e}"),
        }
    }
}

/// An open recording. It closes when this is dropped.
pub struct Recording {
    socket: UnixStream,
    closing: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Recording {
    /// Records one channel of 16 bits at `rate`, `piece` samples at a time, from the source of
    /// that name or the server's default. PulseAudio is asked to take the speakers' sound out of
    /// it (`filter.want`), which it does where it has the modules for it; PipeWire does not know
    /// the wish.
    ///
    /// # Errors
    /// There is no server, or it refused.
    pub fn open(
        rate: u32,
        piece: u32,
        source: Option<&str>,
        take: impl Take,
    ) -> Result<Self, String> {
        let (path, name, cookie) = session()?;
        Self::open_at(&path, &name, cookie, (rate, piece, source), take)
    }

    fn open_at(
        path: &Path,
        name: &str,
        cookie: Vec<u8>,
        (rate, piece, source): (u32, u32, Option<&str>),
        take: impl Take,
    ) -> Result<Self, String> {
        let mut server = Server::open_in_time(path, name, cookie)?;
        let source_name = source.map(CString::new).transpose().map_err(|e| e.to_string())?;
        let mut props = protocol::Props::new();
        props.set(Prop::MediaName, c"Microphone");
        if source.is_none() {
            props.set(Prop::FilterWant, c"echo-cancel");
        }
        let stream: protocol::CreateRecordStreamReply =
            server.ask(&Command::CreateRecordStream(protocol::RecordStreamParams {
                sample_spec: protocol::SampleSpec {
                    format: protocol::SampleFormat::S16Le,
                    channels: 1,
                    sample_rate: rate,
                },
                channel_map: protocol::ChannelMap::new([ChannelPosition::Mono]),
                source_name,
                buffer_attr: protocol::stream::BufferAttr {
                    fragment_size: piece * 2,
                    ..Default::default()
                },
                flags: protocol::stream::StreamFlags { adjust_latency: true, ..Default::default() },
                props,
                ..Default::default()
            }))?;
        let Server { messages, out, version, .. } = server;
        let socket = out;
        let channel = stream.channel;
        let (closing, gone) = (Arc::<AtomicBool>::default(), Arc::<AtomicBool>::default());
        let (closes, ended) = (closing.clone(), gone.clone());
        let thread = thread::Builder::new().name("microphone".to_owned()).spawn(move || {
            if let Err(e) = record(messages, (version, channel), take)
                && !closes.load(Relaxed)
            {
                log::warn!(target: "audio", "PulseAudio: {e}");
            }
            ended.store(true, Relaxed);
        });
        let thread = Some(thread.map_err(|e| e.to_string())?);
        Ok(Self { socket, closing, gone, thread })
    }

    /// Whether the server closed it: nothing more comes.
    #[must_use]
    pub fn is_gone(&self) -> bool {
        self.gone.load(Relaxed)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.closing.store(true, Relaxed);
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    use std::time::Duration;

    const VERSION: u16 = protocol::MAX_VERSION;

    /// The server's side of a connection, after the greeting that each has.
    fn greet(listener: &UnixListener) -> BufReader<UnixStream> {
        let mut peer = BufReader::new(listener.accept().unwrap().0);
        for _ in 0..2 {
            let (n, command) = protocol::read_command_message(&mut peer, VERSION).unwrap();
            let out = peer.get_mut();
            if let Command::Auth(_) = command {
                let (version, use_memfd, use_shm) = (VERSION, false, false);
                let reply = protocol::AuthReply { version, use_memfd, use_shm };
                protocol::write_reply_message(out, n, &reply, VERSION).unwrap();
            } else {
                let reply = protocol::SetClientNameReply { client_id: 1 };
                protocol::write_reply_message(out, n, &reply, VERSION).unwrap();
            }
        }
        peer
    }

    fn socket(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("forge-pulse-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn a_microphone_is_recorded_from_the_named_source_until_it_is_dropped() {
        let path = socket("records");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let mut peer = greet(&listener);
            let (n, command) = protocol::read_command_message(&mut peer, VERSION).unwrap();
            let Command::CreateRecordStream(asked) = command else { panic!("{command:?}") };
            assert_eq!(asked.source_name.as_deref(), Some(c"desk"));
            assert_eq!((asked.sample_spec.channels, asked.sample_spec.sample_rate), (1, 48_000));
            assert_eq!(asked.buffer_attr.fragment_size, 960);
            let reply = protocol::CreateRecordStreamReply {
                channel: 4,
                sample_spec: asked.sample_spec,
                channel_map: asked.channel_map,
                ..Default::default()
            };
            protocol::write_reply_message(peer.get_mut(), n, &reply, VERSION).unwrap();
            let bytes: Vec<u8> = [1i16, -2, 300].iter().flat_map(|s| s.to_le_bytes()).collect();
            protocol::write_memblock(peer.get_mut(), 4, &bytes, 0).unwrap();
            peer.get_mut().flush().unwrap();
            assert_eq!(peer.read(&mut [0]).unwrap(), 0, "the connection is closed");
        });
        let (tell, heard) = mpsc::channel();
        let take = move |samples: &[i16]| drop(tell.send(samples.to_vec()));
        let recording =
            Recording::open_at(&path, "test", vec![], (48_000, 480, Some("desk")), take).unwrap();
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)).unwrap(), [1, -2, 300]);
        assert!(!recording.is_gone());
        drop(recording);
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_sources_are_the_microphones_and_not_the_outputs_monitors() {
        let path = socket("sources");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let mut peer = greet(&listener);
            let (n, _) = protocol::read_command_message(&mut peer, VERSION).unwrap();
            let about = protocol::ServerInfo {
                default_source_name: Some(c"mic".to_owned()),
                ..Default::default()
            };
            protocol::write_reply_message(peer.get_mut(), n, &about, VERSION).unwrap();
            let (n, _) = protocol::read_command_message(&mut peer, VERSION).unwrap();
            let source = |name: &std::ffi::CStr, monitor| protocol::SourceInfo {
                name: name.to_owned(),
                description: Some(name.to_owned()),
                monitor_of_sink_index: monitor,
                sample_spec: protocol::SampleSpec {
                    format: protocol::SampleFormat::S16Le,
                    channels: 1,
                    sample_rate: 48_000,
                },
                channel_map: protocol::ChannelMap::new([ChannelPosition::Mono]),
                cvolume: protocol::ChannelVolume::norm(1),
                ..Default::default()
            };
            let all: protocol::SourceInfoList = vec![
                source(c"out.monitor", Some(1)),
                source(c"mic", None),
                source(c"echo-cancel-source", None),
            ];
            protocol::write_reply_message(peer.get_mut(), n, &all, VERSION).unwrap();
        });
        let found = sources_at(&path, "test", vec![]).unwrap();
        server.join().unwrap();
        let brief: Vec<_> =
            found.iter().map(|s| (s.name.as_str(), s.default, s.echo_cancelled)).collect();
        assert_eq!(brief, [("mic", true, false), ("echo-cancel-source", false, true)]);
        let _ = std::fs::remove_file(&path);
    }
}
