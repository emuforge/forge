//! Compares this machine's decoders with openh264 or with pictures in a file, on a stream in a file:
//!
//! ```sh
//! cargo run --release -p forge-stream --features native --example decoders -- \
//!   STREAM [KIND,KIND...] [--fps 60] [--frames 300] [--no-compare] [--reference PICTURES.yuv]
//! ```
//!
//! The stream is H.264 (`.h264`) or H.265 (`.h265`) as Annex B, or AV1 or VP9 in an IVF file (`.ivf`):
//! what `emuserver-session --dump-h264` writes, or
//! `ffmpeg ... -c:v libx264 -tune zerolatency STREAM.h264`. Nothing here decodes the others on the
//! processor, and they are compared with `ffmpeg -i STREAM -pix_fmt yuv420p PICTURES.yuv`. A kind is a name that `EMUFORGE_HWDEC`
//! takes (`vaapi`, `nvdec`, `videotoolbox`, `mediacodec`, `mediafoundation`...); without one, every
//! kind that opens here is run. Each decoder first plays the stream at its frame rate (`--fps 0`: as
//! fast as it goes), as the app does, and the table says for each:
//!
//! - **CPU**: the whole process' processor time for each frame, a driver's threads included, to the
//!   picture in memory, and then to RGBA.
//! - **delay**: from a frame going in to its picture coming out: the mean, and what 99 of 100 keep.
//! - **none**, **failed**: frames that gave no picture, and that gave an error.
//!
//! Then each decodes the stream beside openh264 or the file, and the pictures are compared as they are shown
//! (RGBA): the largest difference of any byte, and the lowest PSNR of a picture. With no
//! arguments at all, it says which codecs this machine decodes.

use std::time::{Duration, Instant};

use forge_stream::native::{Auto, Decoder, Picture, auto::Kind};
use forge_stream::selkies::VideoFrame;
use forge_stream::selkies::wire::{Codec, VIDEO_HEADER_LEN, VideoHeader};

/// The frames of a stream in a file, whose name says what it is.
fn read(file: &str) -> Vec<VideoFrame> {
    let data = std::fs::read(file).expect("read the stream");
    if !file.ends_with(".ivf") {
        return annex_b(&data, if file.ends_with(".h265") { Codec::H265 } else { Codec::H264 });
    }
    let codec = match &data[8..12] {
        b"AV01" => Codec::Av1,
        b"VP90" => Codec::Vp9,
        other => panic!("an IVF file of {}", String::from_utf8_lossy(other)),
    };
    let (mut at, mut frames) = (32, Vec::new());
    while let Some(size) = data.get(at..at + 4) {
        let from = at + 12;
        at = from + u32::from_le_bytes(size.try_into().unwrap()) as usize;
        let key = frames.is_empty();
        frames.push(frame(codec, key, frames.len(), &data[from..at]));
    }
    frames
}

fn frame(codec: Codec, key: bool, id: usize, data: &[u8]) -> VideoFrame {
    let mut message = vec![0; VIDEO_HEADER_LEN];
    message.extend_from_slice(data);
    let id = id as u16;
    VideoFrame {
        header: VideoHeader {
            codec,
            key,
            id,
            stripe_y: 0,
            width: 0,
            height: 0,
            reference: id.wrapping_sub(1),
        },
        message,
    }
}

/// The frames of an Annex B stream: each starts at the first parameter set, delimiter or message
/// after a slice, or at a slice that starts a picture.
fn annex_b(data: &[u8], codec: Codec) -> Vec<VideoFrame> {
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(found) = data[at..].windows(3).position(|w| w == [0, 0, 1]) {
        let code = at + found;
        starts.push(if code > 0 && data[code - 1] == 0 { code - 1 } else { code });
        at = code + 3;
    }
    let mut frames = Vec::new();
    let (mut from, mut sliced, mut key) = (0, false, false);
    let mut end = |from: usize, to: usize, key: bool| {
        let id = frames.len();
        frames.push(frame(codec, key, id, &data[from..to]));
    };
    for &start in &starts {
        let nal = start + data[start..].iter().position(|&b| b == 1).unwrap_or(0) + 1;
        let head = data.get(nal).copied().unwrap_or(0);
        // The kinds that are parts of a picture, a key frame's among them, and the kinds that may
        // stand ahead of the next one; and where the bit is that a picture's first part has set.
        let (slice, start_kind, idr, first_at) = if codec == Codec::H265 {
            let kind = head >> 1 & 0x3f;
            (kind < 32, matches!(kind, 32..=39), matches!(kind, 16..=21), nal + 2)
        } else {
            let kind = head & 0x1f;
            (matches!(kind, 1..=5), matches!(kind, 6..=9), kind == 5, nal + 1)
        };
        let first = slice && data.get(first_at).is_some_and(|b| b & 0x80 != 0);
        if sliced && (first || start_kind) {
            end(from, start, key);
            (from, sliced, key) = (start, false, false);
        }
        sliced |= slice;
        key |= idr;
    }
    if sliced {
        end(from, data.len(), key);
    }
    frames
}

/// The process' processor time so far, over all its threads.
#[cfg(unix)]
fn cpu_time() -> Duration {
    // SAFETY: getrusage only writes the struct that it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &raw mut usage);
        usage
    };
    let time = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    time(usage.ru_utime) + time(usage.ru_stime)
}

/// The process' processor time so far, over all its threads.
#[cfg(windows)]
fn cpu_time() -> Duration {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessTimes(
            process: *mut std::ffi::c_void,
            created: *mut u64,
            ended: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
    }
    let mut times = [0u64; 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: a FILETIME is eight bytes, and each of the four is one's room.
    unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) };
    Duration::from_nanos((times[2] + times[3]) * 100)
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// Plays the stream at its rate and prints the decoder's line of the table.
fn play(decoder: &mut dyn Decoder, frames: &[VideoFrame], fps: f64) {
    let mut rgba = Vec::new();
    let mut delays = Vec::new();
    let (mut none, mut failed) = (0, 0);
    let (mut decode, mut convert) = (Duration::ZERO, Duration::ZERO);
    let start = Instant::now();
    for (at, frame) in frames.iter().enumerate() {
        if fps > 0.0 {
            let due = Duration::from_secs_f64(at as f64 / fps);
            std::thread::sleep(due.saturating_sub(start.elapsed()));
        }
        let (cpu, came) = (cpu_time(), Instant::now());
        let picture = decoder.decode(frame);
        let delay = came.elapsed();
        decode += cpu_time() - cpu;
        match picture {
            Ok(Some(picture)) => {
                delays.push(delay);
                rgba.resize(picture.width as usize * picture.height as usize * 4, 0);
                let cpu = cpu_time();
                picture.to_rgba(&mut rgba);
                convert += cpu_time() - cpu;
            }
            Ok(None) => none += 1,
            Err(why) => {
                failed += 1;
                if failed <= 3 {
                    eprintln!("frame {at}: {why}");
                }
            }
        }
    }
    delays.sort();
    let mean = delays.iter().sum::<Duration>() / delays.len().max(1) as u32;
    let most = delays.get(delays.len() * 99 / 100).copied().unwrap_or_default();
    println!(
        "{:<16} {:>9.2} {:>9.2} {:>11.2} {:>10.2} {none:>6} {failed:>6}",
        decoder.name(),
        ms(decode) / frames.len() as f64,
        ms(convert) / frames.len() as f64,
        ms(mean),
        ms(most),
    );
}

/// Where the pictures come from that a decoder's are compared with.
enum Reference {
    OpenH264(Box<Auto>),
    /// Planar 4:2:0 pictures one after another.
    File(Vec<u8>),
}

impl Reference {
    /// The picture of a frame, as RGBA in `out`, of the size that the decoder's has.
    fn picture(&mut self, frame: &VideoFrame, (w, h): (u32, u32), out: &mut Vec<u8>) -> bool {
        out.resize(w as usize * h as usize * 4, 0);
        match self {
            Self::OpenH264(software) => match software.decode(frame) {
                Ok(Some(picture)) if (picture.width, picture.height) == (w, h) => {
                    picture.to_rgba(out);
                    true
                }
                _ => false,
            },
            Self::File(pictures) => {
                let size = w as usize * h as usize;
                let quarter = (w as usize).div_ceil(2) * (h as usize).div_ceil(2);
                let at = usize::from(frame.header.id) * (size + 2 * quarter);
                let Some(yuv) = pictures.get(at..at + size + 2 * quarter) else { return false };
                let (y, uv) = yuv.split_at(size);
                Picture::planar(w, h, y, &uv[..quarter], &uv[quarter..]).to_rgba(out);
                true
            }
        }
    }
}

/// Decodes the stream beside the reference and says how far the pictures are apart.
fn compare(
    kind: Kind,
    decoder: &mut dyn Decoder,
    frames: &[VideoFrame],
    reference: &mut Reference,
) {
    let (mut most, mut lowest, mut same, mut compared, mut sizes) = (0u8, f64::MAX, 0, 0, 0);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for frame in frames {
        let Ok(Some(ours)) = decoder.decode(frame) else { continue };
        if !reference.picture(frame, (ours.width, ours.height), &mut b) {
            sizes += 1;
            continue;
        }
        let bytes = b.len();
        a.resize(bytes, 0);
        ours.to_rgba(&mut a);
        let (mut worst, mut squares) = (0, 0u64);
        for (x, y) in a.iter().zip(&b) {
            let off = x.abs_diff(*y);
            worst = worst.max(off);
            squares += u64::from(off) * u64::from(off);
        }
        // Three of four bytes are colors.
        let mean = squares as f64 / (bytes / 4 * 3) as f64;
        if worst > 0 {
            lowest = lowest.min(10.0 * (255.0 * 255.0 / mean).log10());
        }
        most = most.max(worst);
        same += u32::from(worst == 0);
        compared += 1;
    }
    println!(
        "{}: {compared} of {} pictures compared, {same} the same, largest difference {most}{}{}{}",
        decoder.name(),
        frames.len(),
        if most > 0 { format!(", lowest PSNR {lowest:.1} dB") } else { String::new() },
        if sizes > 0 { format!(", {sizes} WITH NONE TO COMPARE") } else { String::new() },
        if decoder.name() == kind.name() { "" } else { " (IT GAVE WAY)" },
    );
}

/// Lets Android's media service answer this program: `MediaCodec` hears from it on Binder's threads,
/// which every app has and a program on the command line starts itself.
#[cfg(target_os = "android")]
fn start_binder() {
    type StartThreadPool = unsafe extern "C" fn();
    // SAFETY: a system library, and a call without arguments that it has from Android 10 on.
    unsafe {
        let library = libc::dlopen(c"libbinder_ndk.so".as_ptr(), libc::RTLD_NOW);
        let call = libc::dlsym(library, c"ABinderProcess_startThreadPool".as_ptr());
        if library.is_null() || call.is_null() {
            eprintln!("no Binder threads: MediaCodec will not answer");
        } else {
            std::mem::transmute::<*mut libc::c_void, StartThreadPool>(call)();
        }
    }
}

fn main() {
    #[cfg(target_os = "android")]
    start_binder();
    if std::env::args().len() == 1 {
        let started = Instant::now();
        let decodes = forge_stream::native::auto::decodes();
        println!("decodes {:?}, found in {:.0} ms", decodes.encoders(), ms(started.elapsed()));
        return;
    }
    let mut reference = None;
    let (mut file, mut kinds, mut fps, mut count, mut comparing) =
        (None, None, 60.0, usize::MAX, true);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fps" => fps = args.next().and_then(|a| a.parse().ok()).expect("--fps RATE"),
            "--frames" => count = args.next().and_then(|a| a.parse().ok()).expect("--frames COUNT"),
            "--no-compare" => comparing = false,
            "--reference" => reference = args.next(),
            _ if file.is_none() => file = Some(arg),
            _ => kinds = Some(arg),
        }
    }
    let file = file.expect("decoders STREAM [KIND,KIND...] [--fps 60] [--frames N]");
    let mut frames = read(&file);
    frames.truncate(count);
    let kinds: Vec<Kind> = match kinds {
        Some(names) => names.split(',').flat_map(|name| Kind::chosen(Some(name))).collect(),
        None => Kind::ALL.to_vec(),
    };
    let keys = frames.iter().filter(|f| f.header.key).count();
    let bytes: usize = frames.iter().map(|f| f.data().len()).sum();
    println!(
        "{file}: {} frames, {keys} key, {} KB each",
        frames.len(),
        bytes / frames.len().max(1) / 1000
    );
    println!("decoder           CPU ms  RGBA ms  delay mean     99 of 100   none failed");
    let codec = frames[0].header.codec;
    if codec == Codec::H264 {
        play(&mut Auto::trying(&[]).expect("openh264"), &frames, fps);
    }
    // It opens with the stream's first frame.
    let opens = |kind: Kind| {
        let mut auto = Auto::trying(&[kind]).ok()?;
        let _ = auto.decode(&frames[0]);
        auto.on_system().then(|| {
            auto.reset();
            auto
        })
    };
    let here: Vec<Kind> = kinds.into_iter().filter(|&kind| opens(kind).is_some()).collect();
    for &kind in &here {
        play(&mut opens(kind).expect("it opened before"), &frames, fps);
    }
    for kind in here.into_iter().filter(|_| comparing) {
        let mut reference = match &reference {
            Some(file) => Reference::File(std::fs::read(file).expect("read the pictures")),
            None if codec == Codec::H264 => {
                Reference::OpenH264(Box::new(Auto::trying(&[]).expect("openh264")))
            }
            None => return,
        };
        compare(kind, &mut opens(kind).expect("it opened before"), &frames, &mut reference);
    }
}
