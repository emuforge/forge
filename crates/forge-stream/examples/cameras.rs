//! **What the cameras of a room cost to decode**, by one kind of decoder:
//!
//! ```sh
//! cargo run --release -p forge-stream --features native --example cameras -- \
//!   KIND [--cameras 4] [--game STREAM.h264] [--seconds 20]
//! ```
//!
//! Each camera is 240x180 at 15 pictures a second, coded by openh264 as the app codes them, and is
//! decoded to RGBA on a thread of its own. A kind is `openh264`, or a name that `EMUFORGE_HWDEC`
//! takes. `--game` decodes a stream beside them at 60 a second, with the platform's own decoder.
//! The line says the processor time of the whole process (and on Android of the system's media
//! services) as a part of one core, its memory, and how long a frame takes to its picture.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use forge_stream::native::{Auto, Decoder, auto::Kind};
use forge_stream::selkies::VideoFrame;
use forge_stream::selkies::wire::{Codec, VIDEO_HEADER_LEN, VideoHeader};

const SIZE: (usize, usize) = (240, 180);

fn frame(id: usize, key: bool, data: &[u8]) -> VideoFrame {
    let id = id as u16;
    VideoFrame {
        header: VideoHeader {
            codec: Codec::H264,
            key,
            id,
            stripe_y: 0,
            width: 0,
            height: 0,
            reference: id.wrapping_sub(1),
        },
        message: [&[0; VIDEO_HEADER_LEN], data].concat(),
    }
}

/// Four seconds of somebody who moves, with a camera's noise.
fn camera(who: usize) -> Vec<VideoFrame> {
    use openh264::OpenH264API;
    use openh264::encoder::{
        BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, Profile,
        RateControlMode, SpsPpsStrategy, UsageType, VuiConfig,
    };
    use openh264::formats::{RgbSliceU8, YUVBuffer};
    let config = EncoderConfig::new()
        .profile(Profile::Baseline)
        .usage_type(UsageType::CameraVideoRealTime)
        .max_frame_rate(FrameRate::from_hz(15.0))
        .rate_control_mode(RateControlMode::Bitrate)
        .bitrate(BitRate::from_bps(350_000))
        .complexity(Complexity::Low)
        .intra_frame_period(IntraFramePeriod::from_num_frames(60))
        .sps_pps_strategy(SpsPpsStrategy::ConstantId)
        .scene_change_detect(false)
        .skip_frames(true)
        .num_threads(1)
        .vui(VuiConfig::bt709());
    let mut encoder =
        Encoder::with_api_config(OpenH264API::from_source(), config).expect("encoder");
    let mut noise = 0x2545_f491_u32 + who as u32;
    let mut frames = Vec::new();
    for at in 0..60 {
        let sway = ((at as f32 / 60.0 + who as f32 / 5.0) * std::f32::consts::TAU).sin() * 24.0;
        let rgb: Vec<u8> = (0..SIZE.0 * SIZE.1)
            .flat_map(|i| {
                let (x, y) = ((i % SIZE.0) as f32, (i / SIZE.0) as f32);
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                let grain = (noise % 9) as f32 - 4.0;
                let (dx, dy) = ((x - 120.0 - sway) / 45.0, (y - 95.0) / 60.0);
                let base = if dx * dx + dy * dy < 1.0 {
                    let eyes = ((dx * 9.0).sin() * (dy * 7.0).cos()) * 18.0;
                    [205.0 + eyes, 160.0 + eyes, 135.0 + eyes]
                } else {
                    [70.0 + x / 4.0, 85.0 + y / 4.0, 110.0]
                };
                base.map(|v| (v + grain).clamp(0.0, 255.0) as u8)
            })
            .collect();
        let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, SIZE));
        let data = encoder.encode(&yuv).expect("a frame").to_vec();
        if !data.is_empty() {
            frames.push(frame(frames.len(), at == 0, &data));
        }
    }
    frames
}

/// The frames of an Annex B stream whose pictures have one slice each.
fn game(data: &[u8]) -> Vec<VideoFrame> {
    let mut frames = Vec::new();
    let (mut from, mut at) = (0, 0);
    let mut slice: Option<bool> = None;
    while let Some(found) = data[at..].windows(3).position(|w| w == [0, 0, 1]) {
        let unit = at + found;
        let kind = data.get(unit + 3).map_or(0, |b| b & 0x1f);
        if let Some(key) = slice.take() {
            frames.push(frame(frames.len(), key, &data[from..unit]));
            from = unit;
        }
        if matches!(kind, 1..=5) {
            slice = Some(kind == 5);
        }
        at = unit + 3;
    }
    if let Some(key) = slice {
        frames.push(frame(frames.len(), key, &data[from..]));
    }
    frames
}

/// Lets Android's media service answer a program on the command line.
#[cfg(target_os = "android")]
fn start_binder() {
    // SAFETY: a system library, and a call without arguments that it has from Android 10 on.
    unsafe {
        let library = libc::dlopen(c"libbinder_ndk.so".as_ptr(), libc::RTLD_NOW);
        let call = libc::dlsym(library, c"ABinderProcess_startThreadPool".as_ptr());
        assert!(!call.is_null(), "no Binder threads");
        std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn()>(call)();
    }
}

/// The processor time so far of this process, and of the system's media services.
#[cfg(unix)]
fn cpu() -> (Duration, Duration) {
    // SAFETY: getrusage only writes the struct that it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &raw mut usage);
        usage
    };
    let time = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    let mut services = Duration::ZERO;
    if cfg!(target_os = "android") {
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let read = |name| std::fs::read_to_string(entry.path().join(name)).unwrap_or_default();
            let name = read("cmdline");
            let name = name.split('\0').next().unwrap_or_default();
            if ["media.c2", "swcodec", "mediaserver"].iter().any(|part| name.contains(part)) {
                let ticks: u64 = read("stat").rsplit_once(')').map_or(0, |(_, rest)| {
                    rest.split_whitespace().skip(11).take(2).flat_map(str::parse::<u64>).sum()
                });
                services += Duration::from_millis(ticks * 10);
            }
        }
    }
    (time(usage.ru_utime) + time(usage.ru_stime), services)
}

#[cfg(not(unix))]
fn cpu() -> (Duration, Duration) {
    (Duration::ZERO, Duration::ZERO)
}

/// The memory that the process has now, in megabytes, where `/proc` says it.
fn memory() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let line = s.lines().find(|l| l.starts_with("VmRSS"))?;
            line.split_whitespace().nth(1)?.parse::<usize>().ok()
        })
        .map_or(0, |kb| kb / 1024)
}

type Delays = Arc<Mutex<Vec<Duration>>>;

/// Decodes these frames over and over at their rate, from `start` until `end`.
fn play(
    mut decoder: Auto,
    frames: Vec<VideoFrame>,
    fps: f64,
    (start, end): (Instant, Instant),
    to_memory: bool,
) -> std::thread::JoinHandle<(&'static str, usize, Delays)> {
    std::thread::spawn(move || {
        let delays = Delays::default();
        if !to_memory {
            let later = Arc::clone(&delays);
            decoder.deliver(Arc::new(move |_, took| later.lock().expect("delays").push(took)));
        }
        decoder.start();
        let (mut rgba, mut missed) = (Vec::new(), 0);
        let _ = decoder.decode(&frames[0]);
        for (at, frame) in frames.iter().cycle().enumerate() {
            let due = start + Duration::from_secs_f64(at as f64 / fps);
            if due >= end {
                break;
            }
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let came = Instant::now();
            match decoder.decode(frame) {
                Ok(Some(picture)) => {
                    delays.lock().expect("delays").push(came.elapsed());
                    if to_memory {
                        rgba.resize(picture.width as usize * picture.height as usize * 4, 0);
                        picture.to_rgba(&mut rgba);
                    }
                }
                Ok(None) if decoder.pending() => {}
                _ => missed += 1,
            }
        }
        (decoder.name(), missed, delays)
    })
}

fn main() {
    #[cfg(target_os = "android")]
    start_binder();
    let (mut kind, mut cameras, mut stream, mut seconds) =
        (String::from("openh264"), 4usize, None, 20u64);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cameras" => cameras = args.next().and_then(|a| a.parse().ok()).expect("a count"),
            "--seconds" => seconds = args.next().and_then(|a| a.parse().ok()).expect("seconds"),
            "--game" => stream = args.next(),
            _ => kind = arg,
        }
    }
    let coded: Vec<_> = (0..cameras).map(camera).collect();
    let size: usize = coded.iter().flatten().map(|f| f.data().len()).sum();
    let bits = size * 8 / 4 / cameras.max(1) / 1000;
    let stream = stream.map(|file| game(&std::fs::read(file).expect("read the stream")));
    let before = memory();
    let start = Instant::now() + Duration::from_millis(1500);
    let end = start + Duration::from_secs(seconds);
    let kinds = Kind::chosen(Some(&kind));
    let faces: Vec<_> = coded
        .into_iter()
        .enumerate()
        .map(|(at, frames)| {
            // They do not come all at once.
            let ahead = Duration::from_millis(at as u64 * 1000 / 15 / cameras as u64);
            let decoder = Auto::trying(&kinds).expect("openh264");
            play(decoder, frames, 15.0, (start + ahead, end), true)
        })
        .collect();
    let game = stream.map(|frames| {
        let decoder = Auto::trying(Kind::platform()).expect("openh264").on_gpu();
        play(decoder, frames, 60.0, (start, end), false)
    });
    std::thread::sleep(start.saturating_duration_since(Instant::now()));
    let from = cpu();
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    let to = cpu();
    let after = memory();
    let of_a_core = |a: Duration, b: Duration| (b - a).as_secs_f64() * 100.0 / seconds as f64;
    print!(
        "{kind:<12} x{cameras} ({bits} kb/s each){} CPU {:.2}% + services {:.2}% of a core, +{} MB",
        if game.is_some() { " + game" } else { "" },
        of_a_core(from.0, to.0),
        of_a_core(from.1, to.1),
        after.saturating_sub(before),
    );
    let say = |what: &str, names: &[&str], missed: usize, mut all: Vec<Duration>| {
        all.sort();
        let ms = |t: Duration| t.as_secs_f64() * 1000.0;
        print!(
            " | {what} {names:?}: {:.2} ms (99%: {:.2}), {} pictures, {missed} missed",
            ms(all.iter().sum()) / all.len().max(1) as f64,
            ms(all.get(all.len() * 99 / 100).copied().unwrap_or_default()),
            all.len(),
        );
    };
    let (mut names, mut missed, mut all) = (Vec::new(), 0, Vec::new());
    for face in faces {
        let (name, lost, delays) = face.join().expect("a camera");
        if !names.contains(&name) {
            names.push(name);
        }
        missed += lost;
        all.append(&mut delays.lock().expect("delays"));
    }
    if cameras > 0 {
        say("cameras", &names, missed, all);
    }
    if let Some(game) = game {
        let (name, missed, delays) = game.join().expect("the game");
        let all = std::mem::take(&mut *delays.lock().expect("delays"));
        say("game", &[name], missed, all);
    }
    println!();
}
