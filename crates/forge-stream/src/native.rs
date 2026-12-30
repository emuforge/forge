//! **The app's side**: the sockets on threads of their own, and the decoders that run on the CPU.
//!
//! [`Stream::start`] takes the stream's socket and the game's, opened by the app (which knows the
//! server, its certificate and its key), and runs each on a thread. The stream's thread reads
//! every message into the [`crate::selkies::Client`], decodes the video ([`Hooks::decoder`]) and the
//! sound (libopus) as they come, and hands the newest picture over ([`Stream::picture`]) and
//! the sound to the app's own feed ([`Hooks::sound`]), which only that thread pushes. The game's
//! thread sends what the app queues ([`Stream::send`]) and passes on what the game says
//! ([`Stream::events`]). Dropping a [`Stream`] leaves the game running, as a guest who leaves a
//! room does: a game ends only by [`ToGame::Quit`], sent before.
//!
//! The video is decoded by what plugs in at [`Decoder`]. [`Auto`] is the one to use: the system's
//! decoder where there is a good one (VAAPI or NVDEC on Linux, VideoToolbox on macOS and iOS), and
//! openh264 on the CPU, which works everywhere, where there is not, or where the system's does not do
//! its work ([`auto`]).

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::selkies::wire::Codec;
use crate::selkies::{Client, Event, VideoFrame};
use tungstenite::{Message, WebSocket};

use crate::game::{FromGame, ToGame};

pub mod auto;
mod h264;
pub mod hardware;
#[cfg(any(target_os = "android", target_os = "linux"))]
#[cfg_attr(target_os = "linux", path = "native/dmabuf.rs")]
pub mod images;
#[cfg(target_os = "android")]
pub mod mediacodec;
#[cfg(target_os = "windows")]
pub mod mediafoundation;
mod shape;
#[cfg(target_vendor = "apple")]
pub mod videotoolbox;
pub mod wt;

pub use auto::Auto;
pub(crate) use shape::Shape;

/// The media carrier for a live stream: either a WebSocket (TCP) or WebTransport (QUIC/UDP).
pub enum MediaLink {
    /// Standard WebSocket stream over TCP/TLS.
    WebSocket(Box<Socket>),
    /// Selkies WebTransport stream over QUIC/HTTP/3 datagrams with FEC parity.
    WebTransport(wt::Client),
}

impl From<Socket> for MediaLink {
    fn from(socket: Socket) -> Self {
        Self::WebSocket(Box::new(socket))
    }
}

impl From<wt::Client> for MediaLink {
    fn from(client: wt::Client) -> Self {
        Self::WebTransport(client)
    }
}

impl MediaLink {
    /// Short identifier of this transport (`"webtransport"` or `"websockets"`).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::WebSocket(_) => "websockets",
            Self::WebTransport(_) => "webtransport",
        }
    }

    fn send_text(&mut self, text: String) -> Result<(), String> {
        match self {
            Self::WebSocket(sock) => sock.send(Message::text(text)).map_err(|e| e.to_string()),
            Self::WebTransport(wt) => wt.send_text(text),
        }
    }

    fn close(self) {
        match self {
            Self::WebSocket(mut sock) => {
                let _ = sock.close(None);
            }
            Self::WebTransport(wt) => wt.close(),
        }
    }
}

/// A connection that a socket runs on: TCP, or TLS over it. Its reads have to time out (a
/// socket's read timeout), so that the thread that reads it also sends.
pub trait Duplex: Read + Write + Send {}
impl<T: Read + Write + Send> Duplex for T {}

/// A WebSocket that the app opened.
pub type Socket = WebSocket<Box<dyn Duplex>>;

/// How long a read waits before the thread looks at what it has to send.
pub const READ_TIMEOUT: Duration = Duration::from_millis(10);

/// How a picture's two chroma planes are laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Chroma {
    /// U and V each in a plane of its own (I420), as openh264 gives them.
    #[default]
    Planar,
    /// U and V in turn in one plane (NV12), as a GPU's decoder gives them; `u` holds it.
    Interleaved,
}

/// A decoded picture, in the YUV 4:2:0 planes it was coded in.
#[derive(Clone, Debug, Default)]
pub struct Picture {
    /// Its width.
    pub width: u32,
    /// Its height.
    pub height: u32,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
    chroma: Chroma,
    /// Whether luma takes the whole byte (0 to 255), and not 16 to 235.
    full_range: bool,
    /// The picture itself where it is on the GPU, and the planes are empty.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    image: Option<Arc<images::Image>>,
}

impl Picture {
    /// A picture of planes without gaps between their rows, at the limited range.
    #[must_use]
    pub fn planar(width: u32, height: u32, y: &[u8], u: &[u8], v: &[u8]) -> Self {
        Self {
            width,
            height,
            y: y.to_vec(),
            u: u.to_vec(),
            v: v.to_vec(),
            y_stride: width as usize,
            uv_stride: width.div_ceil(2) as usize,
            chroma: Chroma::Planar,
            ..Self::default()
        }
    }

    /// The picture in the GPU's memory, where a decoder left it there ([`Auto::for_gpu`]). Then it
    /// is not in memory, and [`Picture::to_rgba`] has only black to give.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    #[must_use]
    pub const fn image(&self) -> Option<&Arc<images::Image>> {
        self.image.as_ref()
    }

    /// Whether luma takes the whole byte (0 to 255), and not 16 to 235.
    #[must_use]
    pub const fn full_range(&self) -> bool {
        self.full_range
    }

    /// Writes it as RGBA, four bytes for each dot and no gaps, into `out`, which has room for
    /// exactly that. Its colors are BT.709, as the stream's 4:2:0 is coded, at the range that the
    /// stream says; the conversion runs on the processor's vector units (`yuv`).
    pub fn to_rgba(&self, out: &mut [u8]) {
        if self.y.is_empty() {
            for dot in out.as_chunks_mut::<4>().0 {
                *dot = [0, 0, 0, 255];
            }
            return;
        }
        let range = if self.full_range { yuv::YuvRange::Full } else { yuv::YuvRange::Limited };
        if self.chroma == Chroma::Interleaved {
            let image = yuv::YuvBiPlanarImage {
                y_plane: &self.y,
                y_stride: self.y_stride as u32,
                uv_plane: &self.u,
                uv_stride: self.uv_stride as u32,
                width: self.width,
                height: self.height,
            };
            let _ = yuv::yuv_nv12_to_rgba(
                &image,
                out,
                self.width * 4,
                range,
                yuv::YuvStandardMatrix::Bt709,
                yuv::YuvConversionMode::default(),
            );
            return;
        }
        let image = yuv::YuvPlanarImage {
            y_plane: &self.y,
            y_stride: self.y_stride as u32,
            u_plane: &self.u,
            u_stride: self.uv_stride as u32,
            v_plane: &self.v,
            v_stride: self.uv_stride as u32,
            width: self.width,
            height: self.height,
        };
        let _ =
            yuv::yuv420_to_rgba(&image, out, self.width * 4, range, yuv::YuvStandardMatrix::Bt709);
    }
}

/// Where a decoder puts a picture that is ready after [`Decoder::decode`] returned, on a thread of
/// its own, with the time it took.
pub type Later = Arc<dyn Fn(Picture, Duration) + Send + Sync>;

/// A video decoder: frames of the stream in, pictures out.
pub trait Decoder: Send {
    /// Gets ready on the thread that decodes, before the first frame: what takes time to open (a
    /// GPU's driver) opens here, and not on the app's own thread.
    fn start(&mut self) {}

    /// Decodes a frame. `Ok(None)` is a frame that gave no picture.
    ///
    /// # Errors
    /// The frame could not be decoded: the stream predicts past it ([`Client::lost_frame`]).
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String>;

    /// Lets it put pictures here as they are ready, rather than have [`Decoder::decode`] wait for
    /// each: one that takes longer than a frame lasts keeps up then.
    fn deliver(&mut self, _to: Later) {}

    /// Whether the last frame's picture is still to come ([`Decoder::deliver`]), so that `Ok(None)`
    /// is no fault.
    fn pending(&self) -> bool {
        false
    }

    /// The pictures have to be in memory from now on, as what shows them cannot draw them from the
    /// GPU's.
    fn in_memory(&mut self) {}

    /// Starts over, for a stream whose server restarted its pipeline: what it held is dropped,
    /// and it decodes from the next key frame.
    fn reset(&mut self) {}

    /// Whether it started over since it was last asked (one that gave way to another, or that lost
    /// what it had), so that it needs a key frame: the stream asks for one rather than predicting
    /// past the frame that failed.
    fn started_over(&mut self) -> bool {
        false
    }

    /// The stream's codec and whether it is 4:4:4, while it does not decode here: nothing of it is
    /// seen until its server sends another format.
    fn refused(&self) -> Option<(Codec, bool)> {
        None
    }

    /// What decodes, for the stats: `openh264`, `VAAPI`, `NVDEC` and so on.
    fn name(&self) -> &'static str {
        "custom"
    }
}

/// Cisco's openh264, on the CPU.
pub struct OpenH264(openh264::decoder::Decoder);

impl OpenH264 {
    /// A decoder.
    ///
    /// # Errors
    /// openh264 could not start.
    pub fn new() -> Result<Self, String> {
        openh264::decoder::Decoder::new().map(Self).map_err(|e| e.to_string())
    }
}

impl Decoder for OpenH264 {
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        use openh264::formats::YUVSource;
        if frame.header.codec != crate::selkies::wire::Codec::H264 {
            return Err(format!("{} is not decoded here", frame.header.codec.name()));
        }
        let Some(yuv) = self.0.decode(frame.data()).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let (width, height) = yuv.dimensions();
        let (y_stride, uv_stride, _) = yuv.strides();
        let rows = |plane: &[u8], stride: usize, rows: usize| plane[..stride * rows].to_vec();
        Ok(Some(Picture {
            width: width as u32,
            height: height as u32,
            y: rows(yuv.y(), y_stride, height),
            u: rows(yuv.u(), uv_stride, height.div_ceil(2)),
            v: rows(yuv.v(), uv_stride, height.div_ceil(2)),
            y_stride,
            uv_stride,
            chroma: Chroma::Planar,
            ..Picture::default()
        }))
    }

    fn reset(&mut self) {
        if let Ok(fresh) = Self::new() {
            *self = fresh;
        }
    }

    fn name(&self) -> &'static str {
        "openh264"
    }
}

/// The sound's rate, which the stream always has.
pub const SOUND_RATE: u32 = 48_000;

/// Where decoded sound goes: left and right in turn, at [`SOUND_RATE`].
pub type SoundSink = Box<dyn FnMut(&[i16]) + Send>;

/// What the app gives the stream's thread.
pub struct Hooks {
    /// A new picture is there ([`Stream::picture`]): it wakes the app.
    pub picture: Box<dyn Fn() + Send>,
    /// Decoded sound at [`SOUND_RATE`], left and right in turn.
    pub sound: SoundSink,
    /// The video decoder.
    pub decoder: Box<dyn Decoder>,
}

/// What the stream's thread measured.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Measured {
    /// Pictures decoded.
    pub pictures: u64,
    /// The last picture's decode, in milliseconds.
    pub decode_ms: f64,
    /// What decodes ([`Decoder::name`]); empty before the first frame.
    pub decoder: &'static str,
    /// The codec of the last picture that came.
    pub codec: Option<Codec>,
    /// The stream's codec and whether it is 4:4:4, while it does not decode here
    /// ([`Decoder::refused`]).
    pub refused: Option<(Codec, bool)>,
    /// What the client counted.
    pub client: crate::selkies::Stats,
    /// The last round trip to the game, in milliseconds: a [`ToGame::Ping`] sent with
    /// [`ping_now`] and its answer, timed as the answer comes.
    pub rtt_ms: Option<f64>,
    /// Active media transport (`"webtransport"` or `"websockets"`).
    pub transport: &'static str,
}

/// The time to put in a [`ToGame::Ping`], for the round trip that [`Measured::rtt_ms`] gives.
#[must_use]
pub fn ping_now() -> f64 {
    now_ms()
}

#[derive(Default)]
struct Shared {
    picture: Mutex<Option<Picture>>,
    measured: Mutex<Measured>,
    ended: Mutex<Option<String>>,
    in_memory: AtomicBool,
    stop: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn timed_out(error: &tungstenite::Error) -> bool {
    matches!(error, tungstenite::Error::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

/// **A game that plays from a server**: its stream and its game socket, each on a thread.
pub struct Stream {
    shared: Arc<Shared>,
    to_game: Sender<String>,
    from_game: Receiver<FromGame>,
    swap_media: Sender<MediaLink>,
    threads: Vec<JoinHandle<()>>,
}

impl Stream {
    /// Starts both threads on sockets that are open.
    #[must_use]
    pub fn start(media: impl Into<MediaLink>, game: Socket, hooks: Hooks) -> Self {
        let media = media.into();
        let shared = Arc::new(Shared::default());
        lock(&shared.measured).transport = media.name();
        let (to_game, game_out) = channel();
        let (game_in, from_game) = channel();
        let (swap_media, swap_rx) = channel();
        let media_shared = Arc::clone(&shared);
        let game_shared = Arc::clone(&shared);
        let threads = vec![
            std::thread::Builder::new()
                .name("stream".into())
                .spawn(move || run_media(media, swap_rx, hooks, &media_shared))
                .expect("a thread for the stream"),
            std::thread::Builder::new()
                .name("stream-game".into())
                .spawn(move || run_game(game, &game_out, &game_in, &game_shared))
                .expect("a thread for the game socket"),
        ];
        Self { shared, to_game, from_game, swap_media, threads }
    }

    /// Replaces the live media transport in place (for example switching between WebSockets and
    /// WebTransport) without interrupting the game socket or emulator.
    pub fn swap_media(&self, next: impl Into<MediaLink>) {
        let _ = self.swap_media.send(next.into());
    }

    /// The newest picture, if there is one that was not taken yet.
    #[must_use]
    pub fn picture(&self) -> Option<Picture> {
        lock(&self.shared.picture).take()
    }

    /// Has the pictures come in memory from now on: the app cannot draw one that is on the GPU
    /// ([`Decoder::in_memory`]).
    pub fn in_memory(&self) {
        self.shared.in_memory.store(true, Ordering::Release);
    }

    /// Sends the game a message.
    pub fn send(&self, message: &ToGame) {
        let _ = self.to_game.send(message.to_text());
    }

    /// What the game said since the last call.
    #[must_use]
    pub fn events(&self) -> Vec<FromGame> {
        self.from_game.try_iter().collect()
    }

    /// Why it ended, once it did.
    #[must_use]
    pub fn ended(&self) -> Option<String> {
        lock(&self.shared.ended).clone()
    }

    /// What the stream's thread measured.
    #[must_use]
    pub fn measured(&self) -> Measured {
        *lock(&self.shared.measured)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn end(shared: &Shared, why: impl Into<String>) {
    lock(&shared.ended).get_or_insert_with(|| why.into());
}

/// Hands a picture to the app.
fn show(shared: &Shared, wake: &Mutex<Box<dyn Fn() + Send>>, picture: Picture, took: Duration) {
    *lock(&shared.picture) = Some(picture);
    let mut measured = lock(&shared.measured);
    measured.pictures += 1;
    measured.decode_ms = took.as_secs_f64() * 1000.0;
    drop(measured);
    lock(wake)();
}

fn run_media(
    mut link: MediaLink,
    swap_rx: Receiver<MediaLink>,
    hooks: Hooks,
    shared: &Arc<Shared>,
) {
    let Hooks { picture: wake, mut sound, mut decoder } = hooks;
    let wake = Arc::new(Mutex::new(wake));
    let mut client = Client::new();
    let mut opus = match opus::Decoder::new(SOUND_RATE, opus::Channels::Stereo) {
        Ok(opus) => Some(opus),
        Err(e) => {
            eprintln!("[stream] no sound: {e}");
            None
        }
    };
    let mut pcm = vec![0i16; 5760 * 2];
    let (later_shared, later_wake) = (Arc::clone(shared), Arc::clone(&wake));
    decoder.deliver(Arc::new(move |picture, took| {
        show(&later_shared, &later_wake, picture, took);
    }));
    decoder.start();
    lock(&shared.measured).transport = link.name();
    for text in client.opened() {
        if link.send_text(text).is_err() {
            return end(shared, "the stream did not open");
        }
    }
    while !shared.stop.load(Ordering::Acquire) {
        if let Ok(next) = swap_rx.try_recv() {
            let old = std::mem::replace(&mut link, next);
            old.close();
            client = Client::new();
            decoder.reset();
            lock(&shared.measured).transport = link.name();
            for text in client.opened() {
                if link.send_text(text).is_err() {
                    return end(shared, "the switched stream did not open");
                }
            }
        }
        let event = match &mut link {
            MediaLink::WebSocket(socket) => match socket.read() {
                Ok(Message::Binary(bytes)) => client.binary(bytes.to_vec(), now_ms()),
                Ok(Message::Text(text)) => client.text(text.as_str()),
                Ok(Message::Close(_)) => return end(shared, "the stream closed"),
                Ok(_) => None,
                Err(e) if timed_out(&e) => None,
                Err(e) => return end(shared, format!("the stream was cut: {e}")),
            },
            MediaLink::WebTransport(wt) => match wt.recv_timeout(READ_TIMEOUT) {
                Ok(wt::Incoming::Binary(bytes)) => client.binary(bytes, now_ms()),
                Ok(wt::Incoming::Text(text)) => client.text(&text),
                Ok(wt::Incoming::Closed(why)) => return end(shared, why),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return end(shared, "the stream closed");
                }
            },
        };
        match event {
            Some(Event::Video(frame)) => {
                let started = Instant::now();
                if shared.in_memory.swap(false, Ordering::AcqRel) {
                    decoder.in_memory();
                }
                let decoded = decoder.decode(&frame);
                if decoder.started_over() || (decoded.is_err() && frame.header.key) {
                    client.need_keyframe(now_ms());
                } else if decoded.is_err() {
                    client.lost_frame(frame.header.id);
                }
                {
                    let mut measured = lock(&shared.measured);
                    (measured.decoder, measured.refused) = (decoder.name(), decoder.refused());
                    measured.codec = Some(frame.header.codec);
                }
                if let Ok(Some(picture)) = decoded {
                    show(shared, &wake, picture, started.elapsed());
                }
            }
            Some(Event::Audio(packets)) => {
                for packet in packets {
                    let Some(opus) = opus.as_mut() else { break };
                    if let Ok(samples) = opus.decode(&packet, &mut pcm, false) {
                        sound(&pcm[..samples * 2]);
                    }
                }
            }
            Some(Event::Reset) => decoder.reset(),
            Some(Event::Quiet | Event::Text(_)) | None => {}
        }
        for text in client.poll(now_ms()) {
            if link.send_text(text).is_err() {
                return end(shared, "the stream was cut");
            }
        }
        lock(&shared.measured).client = client.stats();
    }
    link.close();
}

fn run_game(
    mut socket: Socket,
    out: &Receiver<String>,
    events: &Sender<FromGame>,
    shared: &Shared,
) {
    while !shared.stop.load(Ordering::Acquire) {
        for text in out.try_iter() {
            if socket.send(Message::text(text)).is_err() {
                return end(shared, "the game's connection was cut");
            }
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                if let Some(event) = FromGame::parse(text.as_str()) {
                    if let FromGame::Pong { at } = event {
                        lock(&shared.measured).rtt_ms = Some(now_ms() - at);
                    }
                    if let FromGame::Ended { reason } = &event {
                        end(shared, reason.clone());
                    }
                    let _ = events.send(event);
                }
            }
            Ok(Message::Close(_)) => return end(shared, "the game ended"),
            Ok(_) => {}
            Err(e) if timed_out(&e) => {}
            Err(e) => return end(shared, format!("the game's connection was cut: {e}")),
        }
    }
    for text in out.try_iter() {
        let _ = socket.send(Message::text(text));
    }
    let _ = socket.close(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grey_stays_grey_and_limited_range_reaches_the_ends() {
        let picture = Picture {
            width: 2,
            height: 2,
            y: vec![16, 235, 126, 126],
            u: vec![128],
            v: vec![128],
            y_stride: 2,
            uv_stride: 1,
            chroma: Chroma::Planar,
            ..Picture::default()
        };
        let mut rgba = vec![0; 16];
        picture.to_rgba(&mut rgba);
        assert_eq!(&rgba[..8], &[0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(&rgba[8..12], &[128, 128, 128, 255]);
    }

    #[test]
    fn pure_red_comes_back_red() {
        // BT.709 limited red: Y 63, Cb 102, Cr 240.
        let picture = Picture {
            width: 2,
            height: 2,
            y: vec![63; 4],
            u: vec![102],
            v: vec![240],
            y_stride: 2,
            uv_stride: 1,
            chroma: Chroma::Planar,
            ..Picture::default()
        };
        let mut rgba = vec![0; 16];
        picture.to_rgba(&mut rgba);
        let [r, g, b, _] = [rgba[0], rgba[1], rgba[2], rgba[3]];
        assert!(r >= 250 && g <= 4 && b <= 4, "{r} {g} {b}");
    }

    #[test]
    fn interleaved_chroma_gives_the_same_colors_as_planar() {
        // The GPU's NV12 (U and V in turn) and openh264's I420 of the same red and grey.
        let planar = Picture {
            width: 4,
            height: 2,
            y: vec![63, 63, 126, 126, 63, 63, 126, 126],
            u: vec![102, 128],
            v: vec![240, 128],
            y_stride: 4,
            uv_stride: 2,
            chroma: Chroma::Planar,
            ..Picture::default()
        };
        let interleaved = Picture {
            u: vec![102, 240, 128, 128],
            v: Vec::new(),
            uv_stride: 4,
            chroma: Chroma::Interleaved,
            ..planar.clone()
        };
        let (mut a, mut b) = (vec![0; 32], vec![0; 32]);
        planar.to_rgba(&mut a);
        interleaved.to_rgba(&mut b);
        for (x, y) in a.iter().zip(&b) {
            assert!(x.abs_diff(*y) <= 2, "{a:?} {b:?}");
        }
        assert!(b[0] >= 250 && b[1] <= 4 && b[2] <= 4, "{b:?}");
    }
}
