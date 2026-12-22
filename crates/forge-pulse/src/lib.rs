//! Sound through a PulseAudio server, which PipeWire is too, without a system library.
//!
//! One thread waits for the server's requests, and answers each one with as many samples as it
//! asks for, with one read and one write. It does nothing else. The socket blocks, so a message
//! that comes in parts, or together with others, needs nothing special, and neither does a signal.
//! The messages themselves are made and read by the `pulseaudio` crate. Its client is not used, nor `cpal`'s on top of it:
//! they clear 1 MiB before each read of the socket, ask for the time after each request, and stop
//! for good when a signal interrupts their wait, as when the app is stopped and goes on.
//!
//! The server is asked for the same format and buffers as `cpal`'s client asked it for.

#![forbid(unsafe_code)]

use std::ffi::CString;
use std::io::{self, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pulseaudio::protocol::{self, ChannelPosition, Command, CommandReply, TagStructReader};

pub mod record;

/// How long the server has to answer at first.
const WAIT: Duration = Duration::from_secs(2);
/// More than any message of the server has. No more is read for one.
const LONGEST: u32 = 1 << 20;
/// Left and right, with two bytes each.
const FRAME: usize = 4;

/// What makes the samples, left and right in turn. It has to fill all of them.
pub trait Fill: FnMut(&mut [i16]) + Send + 'static {}
impl<T: FnMut(&mut [i16]) + Send + 'static> Fill for T {}

/// The server's messages, one at a time.
struct Messages<R> {
    from: BufReader<R>,
    data: Vec<u8>,
}

impl<R: Read> Messages<R> {
    fn new(from: R) -> Self {
        Self { from: BufReader::new(from), data: Vec::new() }
    }

    /// Waits for a whole message, and keeps its data. It is a command when this is true, and
    /// otherwise sound, which a server sends only to who records.
    fn wait(&mut self) -> Result<bool, String> {
        let gone = |e: &dyn std::fmt::Display| format!("the server is gone: {e}");
        let head = protocol::read_descriptor(&mut self.from).map_err(|e| gone(&e))?;
        if head.length > LONGEST {
            return Err(format!("a message of {} bytes", head.length));
        }
        // This makes room only for what comes, and clears nothing.
        self.data.clear();
        let length = u64::from(head.length);
        let got = self.from.by_ref().take(length).read_to_end(&mut self.data);
        if got.map_err(|e| gone(&e))? as u64 != length {
            return Err(gone(&"it stopped in the middle of a message"));
        }
        Ok(head.channel == u32::MAX)
    }
}

/// A connection to a server.
struct Server {
    messages: Messages<UnixStream>,
    out: UnixStream,
    version: u16,
    /// The number of the next command.
    next: u32,
}

/// Where the server of this session is, what this program says it is called, and its cookie.
fn session() -> Result<(std::path::PathBuf, String, Vec<u8>), String> {
    let path = pulseaudio::socket_path_from_env().ok_or("no server")?;
    let cookie = pulseaudio::cookie_path_from_env().and_then(|path| std::fs::read(path).ok());
    let program = std::env::current_exe().ok();
    let name = program.as_deref().and_then(Path::file_stem).map(|name| name.to_string_lossy());
    let name = name.unwrap_or("emuforge".into()).into_owned();
    Ok((path, name, cookie.unwrap_or_default()))
}

impl Server {
    /// Opens it on a thread of its own, as neither connecting nor the first answers have a limit
    /// of their own. When there is none in time, the thread is left behind, and closes the
    /// connection if it ever gets one.
    fn open_in_time(path: &Path, name: &str, cookie: Vec<u8>) -> Result<Self, String> {
        let (done, opened) = mpsc::channel();
        let (path, name) = (path.to_owned(), name.to_owned());
        thread::spawn(move || done.send(Self::open(&path, &name, cookie)));
        opened.recv_timeout(WAIT).map_err(|_| "no answer")?
    }

    fn open(path: &Path, name: &str, cookie: Vec<u8>) -> Result<Self, String> {
        let out = UnixStream::connect(path).map_err(|e| e.to_string())?;
        let messages = Messages::new(out.try_clone().map_err(|e| e.to_string())?);
        let mut server = Self { messages, out, version: protocol::MAX_VERSION, next: 0 };
        let auth: protocol::AuthReply = server.ask(&Command::Auth(protocol::AuthParams {
            version: protocol::MAX_VERSION,
            supports_shm: false,
            supports_memfd: false,
            cookie,
        }))?;
        server.version = auth.version.min(protocol::MAX_VERSION);
        let mut about = protocol::Props::new();
        about.set(protocol::Prop::ApplicationName, CString::new(name).unwrap_or_default());
        let id = CString::new(std::process::id().to_string()).unwrap_or_default();
        about.set(protocol::Prop::ApplicationProcessId, id);
        let _: protocol::SetClientNameReply = server.ask(&Command::SetClientName(about))?;
        Ok(server)
    }

    /// Sends a command, and waits for its answer.
    fn ask<T: CommandReply>(&mut self, command: &Command) -> Result<T, String> {
        let number = self.next;
        self.next += 1;
        send(&mut self.out, number, command, self.version).map_err(|e| e.to_string())?;
        loop {
            if !self.messages.wait()? {
                continue;
            }
            let mut data = self.messages.data.as_slice();
            match Command::read_tag_prefixed(&mut data, self.version) {
                Ok((n, Command::Reply)) if n == number => {
                    let mut reply = TagStructReader::new(&mut data, self.version);
                    return reply.read().map_err(|e| e.to_string());
                }
                Ok((n, Command::Error(e))) if n == number => return Err(e.to_string()),
                // It also says what happens elsewhere.
                _ => {}
            }
        }
    }
}

/// Sends a command in one piece.
fn send(out: &mut impl Write, number: u32, command: &Command, version: u16) -> io::Result<()> {
    let mut message = Vec::new();
    protocol::encode_command_message(&mut message, number, command, version)
        .map_err(io::Error::other)?;
    out.write_all(&message)
}

/// Answers the server's requests until it is gone or closes the stream. `wanted` is how many
/// bytes it has asked for already.
fn play<R: Read, W: Write>(
    mut messages: Messages<R>,
    out: &Mutex<W>,
    (version, channel): (u16, u32),
    mut wanted: usize,
    mut fill: impl Fill,
) -> Result<(), String> {
    let (mut samples, mut message) = (Vec::new(), Vec::new());
    loop {
        while wanted >= FRAME {
            let length = wanted.min(protocol::MAX_MEMBLOCKQ_LENGTH) / FRAME * FRAME;
            samples.resize(length / 2, 0);
            fill(&mut samples);
            let mut head = [0; protocol::DESCRIPTOR_SIZE];
            let about = protocol::Descriptor {
                length: length as u32,
                channel,
                offset: 0,
                flags: protocol::DescriptorFlags::empty(),
            };
            protocol::encode_descriptor(&mut head, &about);
            message.clear();
            message.extend_from_slice(&head);
            message.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
            let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
            out.write_all(&message).map_err(|e| format!("the server is gone: {e}"))?;
            wanted -= length;
        }
        if !messages.wait()? {
            continue;
        }
        match Command::read_tag_prefixed(&mut messages.data.as_slice(), version) {
            Ok((_, Command::Request(request))) if request.channel == channel => {
                wanted += request.length as usize;
            }
            Ok((_, Command::PlaybackStreamKilled(killed))) if killed == channel => {
                return Err("the server closed the stream".to_owned());
            }
            Ok((_, Command::Error(e))) => log::warn!(target: "audio", "PulseAudio: {e}"),
            Ok(_) => {}
            Err(e) => log::warn!(target: "audio", "PulseAudio: a message that is not known: {e}"),
        }
    }
}

/// An open stream. It closes when this is dropped.
pub struct Stream {
    out: Arc<Mutex<UnixStream>>,
    /// The same socket. This one is for closing, which never waits for `out`.
    socket: UnixStream,
    version: u16,
    channel: u32,
    closing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    /// Opens the default device for two channels of 16 bits. `period` is how many frames of sound
    /// it is asked to take at once, and `fill` makes them. Without one, the server decides, and
    /// what it keeps can be up to seconds of sound.
    pub fn open(rate: u32, period: Option<u32>, fill: impl Fill) -> Result<Self, String> {
        let (path, name, cookie) = session()?;
        Self::open_at(&path, &name, cookie, (rate, period), fill)
    }

    fn open_at(
        path: &Path,
        name: &str,
        cookie: Vec<u8>,
        (rate, period): (u32, Option<u32>),
        fill: impl Fill,
    ) -> Result<Self, String> {
        let buffer_attr = match period {
            // Two periods are kept there, and it asks for one at a time. With
            // `adjust_latency`, the two are all the delay that there is up to the speaker.
            Some(period) => {
                let most = (protocol::MAX_MEMBLOCKQ_LENGTH / (2 * FRAME)) as u32;
                if !(1..=most).contains(&period) {
                    return Err(format!("{period} frames at once, and not 1 to {most}"));
                }
                let length = period * FRAME as u32;
                protocol::stream::BufferAttr {
                    max_length: 2 * length,
                    target_length: 2 * length,
                    minimum_request_length: length,
                    ..Default::default()
                }
            }
            None => Default::default(),
        };

        let mut server = Server::open_in_time(path, name, cookie)?;

        let sink: protocol::SinkInfo =
            server.ask(&Command::GetSinkInfo(protocol::GetSinkInfo {
                index: None,
                name: Some(protocol::DEFAULT_SINK.to_owned()),
            }))?;
        let stream: protocol::CreatePlaybackStreamReply =
            server.ask(&Command::CreatePlaybackStream(protocol::PlaybackStreamParams {
                sink_index: Some(sink.index),
                sample_spec: protocol::SampleSpec {
                    format: protocol::SampleFormat::S16Le,
                    channels: 2,
                    sample_rate: rate,
                },
                channel_map: protocol::ChannelMap::new([
                    ChannelPosition::FrontLeft,
                    ChannelPosition::FrontRight,
                ]),
                buffer_attr,
                flags: protocol::stream::StreamFlags {
                    start_corked: true,
                    adjust_latency: period.is_some(),
                    ..Default::default()
                },
                ..Default::default()
            }))?;

        let Server { messages, out, version, .. } = server;
        let socket = out.try_clone().map_err(|e| e.to_string())?;
        let out = Arc::new(Mutex::new(out));
        let (channel, wanted) = (stream.channel, stream.requested_bytes as usize);
        let closing = Arc::new(AtomicBool::new(false));
        let (shared, closes) = (out.clone(), closing.clone());
        let thread = thread::Builder::new().name("sound".to_owned()).spawn(move || {
            // It also ends when the stream is dropped, which is no reason to say anything.
            if let Err(e) = play(messages, &shared, (version, channel), wanted, fill)
                && !closes.load(Relaxed)
            {
                log::warn!(target: "audio", "PulseAudio: {e}");
            }
        });
        let thread = Some(thread.map_err(|e| e.to_string())?);
        let stream = Self { out, socket, version, channel, closing, thread };
        stream.pause(false)?;
        Ok(stream)
    }

    /// Stops or goes on. While it is stopped, the server asks for nothing.
    pub fn pause(&self, paused: bool) -> Result<(), String> {
        let cork = protocol::CorkStreamParams { channel: self.channel, cork: paused };
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        // Nobody waits for the answer, so its number does not matter. If there is an error, the
        // thread logs it.
        send(&mut *out, u32::MAX - 1, &Command::CorkPlaybackStream(cork), self.version)
            .map_err(|e| e.to_string())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.closing.store(true, Relaxed);
        // The server closes the stream with the connection, and the thread's wait ends.
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::time::Instant;

    const VERSION: u16 = protocol::MAX_VERSION;

    /// Gives at most `most` bytes at once, and is interrupted before each time.
    struct Parts<'a> {
        data: &'a [u8],
        most: usize,
        interrupted: bool,
    }

    impl Read for Parts<'_> {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            self.interrupted = !self.interrupted;
            if self.interrupted {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let most = self.most.min(to.len());
            self.data.by_ref().take(most as u64).read(to)
        }
    }

    fn command(command: &Command) -> Vec<u8> {
        let mut message = Vec::new();
        send(&mut message, u32::MAX, command, VERSION).unwrap();
        message
    }

    fn request(channel: u32, length: u32) -> Vec<u8> {
        command(&Command::Request(protocol::Request { channel, length }))
    }

    /// The channel and the data of each message with sound.
    fn sound(mut sent: &[u8]) -> Vec<(u32, Vec<u8>)> {
        let mut all = Vec::new();
        while !sent.is_empty() {
            let head = protocol::read_descriptor(&mut sent).unwrap();
            let (data, rest) = sent.split_at(head.length as usize);
            all.push((head.channel, data.to_vec()));
            sent = rest;
        }
        all
    }

    /// Fills with 1, 2, 3 and so on.
    fn counting() -> impl Fill {
        let mut last = 0i16;
        move |out: &mut [i16]| {
            for sample in out {
                last = last.wrapping_add(1);
                *sample = last;
            }
        }
    }

    #[test]
    fn messages_in_parts_or_together_are_read_whole_also_when_interrupted() {
        // The second one is larger than what is read at once.
        let mut long = Vec::new();
        protocol::write_memblock(&mut long, 5, &[7; 30_000], 0).unwrap();
        let all = [request(1, 2048), long, request(1, 4)];
        let together = all.concat();
        for most in [1, 3, 19, 20, 21, 1000, usize::MAX] {
            let from = Parts { data: &together, most, interrupted: false };
            let mut messages = Messages::new(from);
            for (message, is_command) in all.iter().zip([true, false, true]) {
                assert_eq!(messages.wait(), Ok(is_command), "{most}");
                assert_eq!(messages.data, message[protocol::DESCRIPTOR_SIZE..], "{most}");
            }
            assert!(messages.wait().is_err(), "{most}");
        }
    }

    #[test]
    fn a_message_that_stops_in_the_middle_or_is_too_long_is_an_error() {
        let whole = request(1, 2048);
        for length in 0..whole.len() {
            assert!(Messages::new(&whole[..length]).wait().is_err(), "{length}");
        }
        assert!(Messages::new(&whole[..]).wait().is_ok());

        let mut head = [0; protocol::DESCRIPTOR_SIZE];
        let about = protocol::Descriptor {
            length: LONGEST + 1,
            channel: u32::MAX,
            offset: 0,
            flags: protocol::DescriptorFlags::empty(),
        };
        protocol::encode_descriptor(&mut head, &about);
        let mut messages = Messages::new(&head[..]);
        assert_eq!(messages.wait(), Err(format!("a message of {} bytes", LONGEST + 1)));
        assert_eq!(messages.data.capacity(), 0);
    }

    #[test]
    fn each_request_gets_as_much_as_it_asks_for_and_only_for_its_own_stream() {
        let from = [
            request(3, 8),
            request(4, 400),
            command(&Command::Started(3)),
            // Half a frame waits for the rest of it.
            request(3, 6),
            request(3, 2),
            command(&Command::PlaybackStreamKilled(4)),
            request(3, 4),
            command(&Command::PlaybackStreamKilled(3)),
            request(3, 4),
        ]
        .concat();
        for most in [1, usize::MAX] {
            let from = Messages::new(Parts { data: &from, most, interrupted: false });
            let out = Mutex::new(Vec::new());
            let end = play(from, &out, (VERSION, 3), 4, counting());
            assert_eq!(end, Err("the server closed the stream".to_owned()));
            let sent = sound(&out.into_inner().unwrap());
            assert!(sent.iter().all(|&(channel, _)| channel == 3));
            let sizes: Vec<_> = sent.iter().map(|(_, data)| data.len()).collect();
            assert_eq!(sizes, [4, 8, 4, 4, 4]);
            let all: Vec<u8> = sent.into_iter().flat_map(|(_, data)| data).collect();
            let expected: Vec<u8> = (1..=12i16).flat_map(i16::to_le_bytes).collect();
            assert_eq!(all, expected);
        }
    }

    /// A folder of its own for each test, which goes away with it.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("forge-pulse-{name}-{}", std::process::id());
            let folder = Self(std::env::temp_dir().join(name));
            std::fs::create_dir_all(&folder.0).unwrap();
            folder
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The server's side of a connection.
    struct Peer(BufReader<UnixStream>);

    impl Peer {
        fn next(&mut self) -> (u32, Command) {
            protocol::read_command_message(&mut self.0, VERSION).unwrap()
        }

        fn reply(&mut self, number: u32, reply: &impl CommandReply) {
            protocol::write_reply_message(self.0.get_mut(), number, reply, VERSION).unwrap();
        }

        /// Answers until there is a stream, and gives what was asked of it. `wanted` is how many
        /// bytes it asks for at once.
        fn open(socket: UnixStream, wanted: u32) -> (Self, protocol::PlaybackStreamParams) {
            let mut peer = Self(BufReader::new(socket));
            let (n, Command::Auth(auth)) = peer.next() else { panic!() };
            assert_eq!(auth.cookie, [1, 2, 3]);
            let (version, use_memfd, use_shm) = (VERSION, false, false);
            peer.reply(n, &protocol::AuthReply { version, use_memfd, use_shm });
            let (n, Command::SetClientName(_)) = peer.next() else { panic!() };
            peer.reply(n, &protocol::SetClientNameReply { client_id: 1 });
            let (n, Command::GetSinkInfo(_)) = peer.next() else { panic!() };
            // Something else comes first.
            peer.0.get_mut().write_all(&command(&Command::Started(9))).unwrap();
            peer.reply(n, &protocol::SinkInfo::new_dummy(6));
            let (n, Command::CreatePlaybackStream(asked)) = peer.next() else { panic!() };
            let reply = protocol::CreatePlaybackStreamReply {
                channel: 3,
                requested_bytes: wanted,
                sample_spec: asked.sample_spec,
                channel_map: asked.channel_map,
                ..Default::default()
            };
            peer.reply(n, &reply);
            (peer, asked)
        }

        /// The next message, as it is.
        fn raw(&mut self) -> (u32, Vec<u8>) {
            let head = protocol::read_descriptor(&mut self.0).unwrap();
            let mut data = vec![0; head.length as usize];
            self.0.read_exact(&mut data).unwrap();
            (head.channel, data)
        }

        /// The next `sound` messages with sound and one command, in any order.
        fn sound_and_command(&mut self, sound: usize) -> (Vec<usize>, Command) {
            let (mut sizes, mut found) = (Vec::new(), None);
            while sizes.len() < sound || found.is_none() {
                let (channel, data) = self.raw();
                if channel == 3 {
                    sizes.push(data.len());
                } else {
                    let read = Command::read_tag_prefixed(&mut &data[..], VERSION);
                    found = Some(read.unwrap().1);
                }
            }
            (sizes, found.unwrap())
        }
    }

    fn open(path: &Path) -> Result<Stream, String> {
        Stream::open_at(path, "test", vec![1, 2, 3], (48_000, Some(512)), counting())
    }

    fn cork(cork: bool) -> Command {
        Command::CorkPlaybackStream(protocol::CorkStreamParams { channel: 3, cork })
    }

    #[test]
    fn a_stream_asks_for_two_periods_plays_pauses_and_closes() {
        let folder = Folder::new("plays");
        let path = folder.0.join("native");
        let listener = UnixListener::bind(&path).unwrap();
        let (paused, pausing) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut peer, asked) = Peer::open(listener.accept().unwrap().0, 4096);
            assert_eq!(asked.sink_index, Some(6));
            assert_eq!(asked.sample_spec.sample_rate, 48_000);
            assert_eq!(asked.buffer_attr.max_length, 4096);
            assert_eq!(asked.buffer_attr.target_length, 4096);
            assert_eq!(asked.buffer_attr.minimum_request_length, 2048);
            assert!(asked.flags.start_corked && asked.flags.adjust_latency);
            assert_eq!(peer.sound_and_command(1), (vec![4096], cork(false)));
            let requests = [request(3, 2048), request(3, 2048)].concat();
            peer.0.get_mut().write_all(&requests).unwrap();
            assert_eq!([peer.raw().1.len(), peer.raw().1.len()], [2048, 2048]);
            paused.send(()).unwrap();
            assert_eq!(peer.sound_and_command(0).1, cork(true));
            assert_eq!(peer.sound_and_command(0).1, cork(false));
            paused.send(()).unwrap();
            assert_eq!(peer.0.read(&mut [0]).unwrap(), 0, "the connection is closed");
        });
        let stream = open(&path).unwrap();
        pausing.recv().unwrap();
        stream.pause(true).unwrap();
        stream.pause(false).unwrap();
        pausing.recv().unwrap();
        // This waits for its thread, which waits for the server.
        drop(stream);
        server.join().unwrap();
    }

    #[test]
    fn without_a_period_the_server_decides_about_its_buffers() {
        let folder = Folder::new("default");
        let path = folder.0.join("native");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut peer, asked) = Peer::open(listener.accept().unwrap().0, 40_000);
            let (asked, default) = (asked.buffer_attr, protocol::stream::BufferAttr::default());
            assert_eq!(asked.max_length, default.max_length);
            assert_eq!(asked.target_length, default.target_length);
            assert_eq!(asked.minimum_request_length, default.minimum_request_length);
            assert_eq!(peer.sound_and_command(1), (vec![40_000], cork(false)));
        });
        let stream =
            Stream::open_at(&path, "test", vec![1, 2, 3], (48_000, None), counting()).unwrap();
        server.join().unwrap();
        drop(stream);
    }

    #[test]
    fn a_period_that_no_server_can_have_is_refused() {
        for period in [0, u32::MAX, u32::MAX / 8 + 1] {
            let path = Path::new("/nowhere");
            let open = Stream::open_at(path, "test", vec![], (48_000, Some(period)), counting());
            assert!(open.err().unwrap().contains("frames at once"), "{period}");
        }
    }

    #[test]
    fn a_server_that_goes_away_ends_the_thread_and_nothing_waits_for_it() {
        let folder = Folder::new("goes");
        let path = folder.0.join("native");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut peer, _) = Peer::open(listener.accept().unwrap().0, 2048);
            peer.sound_and_command(1);
            // Half of a message.
            peer.0.get_mut().write_all(&request(3, 2048)[..30]).unwrap();
        });
        let stream = open(&path).unwrap();
        server.join().unwrap();
        let began = Instant::now();
        while !stream.thread.as_ref().unwrap().is_finished() {
            assert!(began.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(1));
        }
        assert!(stream.pause(true).is_err());
    }

    #[test]
    fn without_a_server_or_an_answer_opening_fails_so_that_another_way_is_tried() {
        let folder = Folder::new("none");
        let path = folder.0.join("native");
        assert!(open(&path).is_err());
        let listener = UnixListener::bind(&path).unwrap();
        // It takes the connection and says nothing.
        assert_eq!(open(&path).err(), Some("no answer".to_owned()));
        drop(listener);

        let path = folder.0.join("refuses");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let mut socket = listener.accept().unwrap().0;
            let (n, _) =
                protocol::read_command_message(&mut BufReader::new(&socket), VERSION).unwrap();
            protocol::write_error(&mut socket, n, &protocol::PulseError::AccessDenied).unwrap();
        });
        assert!(open(&path).is_err());
        server.join().unwrap();
    }
}
