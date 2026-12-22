//! **A stream's pictures, decoded and drawn as the app does it**, without an app: a program on the
//! command line. On an Android phone its window is an image reader's, and on Linux one of the
//! desktop's.
//!
//! ```sh
//! cargo run --release -p forge-app --example stream_pictures -- STREAM.h264 WAY
//!
//! cargo ndk -t arm64-v8a -P 30 build --release -p forge-app --example stream_pictures
//! adb push target/aarch64-linux-android/release/examples/stream_pictures STREAM.h264 /data/local/tmp/
//! adb shell /data/local/tmp/stream_pictures /data/local/tmp/STREAM.h264 WAY [--window 2992x1344] \
//!   [--fps 60] [--seconds 20] [--compare] [--frames 300]
//! ```
//!
//! The stream is H.264 as Annex B, with a frame for each picture. A way is one of
//!
//! - `gpu`: the system's decoder, whose pictures are drawn from the GPU's memory;
//! - `memory`: the system's decoder, whose pictures are copied, converted and uploaded;
//! - `software`: openh264, whose pictures are converted and uploaded.
//!
//! It plays the stream at its rate, over and over for `--seconds`, and says how much processor time
//! a frame takes, of this program and of the system's media services, how long a frame takes to
//! its picture, and to the window. `--compare` holds each picture, read back from the GPU, against
//! openh264's. Halfway the window goes and comes back, as it does for an app in the background, and
//! for the last quarter the pictures come in memory.

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn main() {
    eprintln!("this is for Android and Linux");
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn main() {
    plays::main();
}

#[cfg(any(target_os = "android", target_os = "linux"))]
mod plays {
    use std::collections::HashMap;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;

    #[cfg(target_os = "linux")]
    use forge_app::screen::HardwarePlane;
    use forge_app::screen::{HardwarePicture, Screen};
    use forge_app::video::Video;
    use forge_stream::native::{Auto, Decoder, Picture, auto::Kind};
    use forge_stream::selkies::VideoFrame;
    use forge_stream::selkies::wire::{Codec, VIDEO_HEADER_LEN, VideoHeader};

    /// The frames of an Annex B stream, each of which ends with its picture's only slice, or its
    /// last one.
    fn frames(data: &[u8]) -> Vec<VideoFrame> {
        let mut units = Vec::new();
        let mut at = 0;
        while let Some(found) = data[at..].windows(3).position(|w| w == [0, 0, 1]) {
            units.push(at + found);
            at += found + 3;
        }
        let kind = |unit: usize| data.get(unit + 3).map_or(0, |b| b & 0x1f);
        let mut frames: Vec<VideoFrame> = Vec::new();
        let (mut from, mut sliced) = (0, None);
        let mut end = |from: usize, to: usize, key: bool| {
            let id = frames.len() as u16;
            frames.push(VideoFrame {
                header: VideoHeader {
                    codec: Codec::H264,
                    key,
                    id,
                    stripe_y: 0,
                    width: 0,
                    height: 0,
                    reference: id.wrapping_sub(1),
                },
                message: [&[0; VIDEO_HEADER_LEN], &data[from..to]].concat(),
            });
        };
        for &unit in &units {
            let slice = matches!(kind(unit), 1..=5);
            let first = slice && data.get(unit + 4).is_some_and(|b| b & 0x80 != 0);
            if let Some(key) = sliced
                && (first || matches!(kind(unit), 6..=9))
            {
                end(from, unit, key);
                (from, sliced) = (unit, None);
            }
            if slice {
                sliced = Some(kind(unit) == 5);
            }
        }
        if let Some(key) = sliced {
            end(from, data.len(), key);
        }
        frames
    }

    /// Runs this with what opens the window, and opens it again.
    #[cfg(target_os = "android")]
    fn with_windows((width, height): (i32, i32), run: impl FnOnce(&dyn Fn() -> Video)) {
        use ndk::hardware_buffer::HardwareBufferUsage;
        use ndk::media::image_reader::{AcquireResult, ImageFormat, ImageReader};
        start_binder();
        let sampled = HardwareBufferUsage::GPU_SAMPLED_IMAGE;
        let mut shown =
            ImageReader::new_with_usage(width, height, ImageFormat::RGBA_8888, sampled, 3)
                .expect("an image reader");
        shown
            .set_image_listener(Box::new(|reader| {
                if let Ok(AcquireResult::Image(image)) = reader.acquire_latest_image() {
                    drop(image);
                }
            }))
            .expect("a listener");
        let window = shown.window().expect("its window");
        run(&|| Video::on_android(window.clone(), (1, 1)).expect("OpenGL"));
    }

    /// Runs this with what opens the window, and opens it again.
    #[cfg(target_os = "linux")]
    fn with_windows((width, height): (i32, i32), run: impl FnOnce(&dyn Fn() -> Video)) {
        use winit::event_loop::{ActiveEventLoop, EventLoop};
        struct App<F>(Option<F>);
        impl<F: FnOnce(&dyn Fn() -> Video)> winit::application::ApplicationHandler for App<F> {
            fn resumed(&mut self, events: &ActiveEventLoop) {
                if let Some(run) = self.0.take() {
                    run(&|| Video::new(events, "stream", (1, 1), false).expect("a window"));
                }
                events.exit();
            }
            fn window_event(
                &mut self,
                _: &ActiveEventLoop,
                _: winit::window::WindowId,
                _: winit::event::WindowEvent,
            ) {
            }
        }
        forge_app::shell::set_initial_window_size(Some((width as u32, height as u32)));
        let events = EventLoop::new().expect("a desktop");
        events.run_app(&mut App(Some(run))).expect("the windows");
    }

    /// Lets the media service answer: every app has Binder's threads, and a program on the command
    /// line starts them itself.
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

    /// The processor time of the system's media services so far, by their names: what `/proc` says
    /// where it may be read.
    fn services() -> HashMap<String, Duration> {
        let mut out = HashMap::new();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let path = entry.path();
            let read = |name| std::fs::read_to_string(path.join(name)).unwrap_or_default();
            let line = read("cmdline");
            let name = line.split('\0').next().unwrap_or_default();
            let name = name.rsplit('/').next().unwrap_or_default();
            if !["media.c2", "codec", "mediaserver"].iter().any(|part| name.contains(part)) {
                continue;
            }
            let stat = read("stat");
            let Some((_, rest)) = stat.rsplit_once(')') else { continue };
            let ticks: u64 =
                rest.split_whitespace().skip(11).take(2).flat_map(str::parse::<u64>).sum();
            *out.entry(name.to_owned()).or_default() += Duration::from_millis(ticks * 10);
        }
        out
    }

    fn put(video: &mut Video, picture: &Picture) {
        let (mut memory, mut scratch) = (Vec::new(), Vec::new());
        let mut screen = Screen::new(Some(video), &mut memory, &mut scratch);
        if let Some(image) = picture.image() {
            let image = Arc::clone(image);
            #[cfg(target_os = "linux")]
            let shown = HardwarePicture {
                planes: image.planes().map(|p| HardwarePlane {
                    fd: p.fd.as_raw_fd(),
                    format: p.format,
                    modifier: p.modifier,
                    offset: p.offset,
                    pitch: p.pitch,
                }),
                size: (picture.width, picture.height),
                full_range: picture.full_range(),
                holds: Box::new(image),
            };
            #[cfg(target_os = "android")]
            let shown = HardwarePicture {
                buffer: image.buffer(),
                size: (picture.width, picture.height),
                corner: image.corner(),
                full_range: picture.full_range(),
                rgba: false,
                ready: image.ready(),
                give_back: Box::new(move |fence| image.drawn(fence)),
            };
            screen.hardware(shown).expect("OpenGL draws it");
        } else {
            picture.to_rgba(screen.pixels(picture.width, picture.height));
        }
        let _ = screen.done();
    }

    fn compare(open: &dyn Fn() -> Video, decoder: &mut dyn Decoder, frames: &[VideoFrame]) {
        let mut video = open();
        let mut software = Auto::trying(&[]).expect("openh264");
        let (mut most, mut lowest, mut squares, mut count) = (0, f64::MAX, 0.0, 0);
        let (mut far, mut on_gpu) = (0u64, 0);
        for (at, frame) in frames.iter().enumerate() {
            if at == frames.len() / 2 {
                let (_, last) = video.picture().expect("the last picture");
                assert!(last.iter().any(|&b| b != 0));
                drop(video);
                video = open();
            }
            if at == frames.len() * 3 / 4 {
                decoder.in_memory();
            }
            let ours = decoder.decode(frame);
            if decoder.started_over() {
                println!("frame {at}: it needs a key frame, and goes on from the first");
                for before in &frames[..at] {
                    let _ = decoder.decode(before);
                }
            }
            let ours = ours.ok().flatten().or_else(|| decoder.decode(frame).ok().flatten());
            let ours = ours.expect("a picture");
            let theirs = software.decode(frame).expect("openh264").expect("a picture");
            on_gpu += u32::from(ours.image().is_some());
            put(&mut video, &ours);
            video.show();
            let (size, a) = video.picture().expect("read back");
            assert_eq!(size, (theirs.width, theirs.height));
            let mut b = vec![0; a.len()];
            theirs.to_rgba(&mut b);
            let mut sum = 0u64;
            for (x, y) in a.iter().zip(&b) {
                let off = x.abs_diff(*y);
                most = most.max(off);
                far += u64::from(off > 2);
                sum += u64::from(off) * u64::from(off);
            }
            let mean = sum as f64 / (a.len() / 4 * 3) as f64;
            squares += mean;
            lowest = lowest.min(10.0 * (65025.0 / mean.max(1e-9)).log10());
            count += 1;
            assert_eq!(video.error(), None);
        }
        println!(
            "{count} pictures read back, {on_gpu} of them from the GPU's memory: largest difference {most}, {far} bytes off by more than 2, \
             mean square {:.4}, lowest PSNR {lowest:.1} dB",
            squares / f64::from(count),
        );
    }

    pub fn main() {
        let (mut file, mut way, mut window) = (None, None, (2992, 1344));
        let (mut fps, mut seconds, mut comparing, mut most) = (60.0, 20.0, false, usize::MAX);
        let mut args = std::env::args().skip(1);
        let number = |arg: Option<String>| arg.and_then(|a| a.parse().ok()).expect("a number");
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--window" => {
                    let size = args.next().expect("--window WIDTHxHEIGHT");
                    let (w, h) = size.split_once('x').expect("--window WIDTHxHEIGHT");
                    window = (w.parse().expect("a width"), h.parse().expect("a height"));
                }
                "--fps" => fps = number(args.next()),
                "--seconds" => seconds = number(args.next()),
                "--compare" => comparing = true,
                "--frames" => most = number(args.next()) as usize,
                _ if file.is_none() => file = Some(arg),
                _ => way = Some(arg),
            }
        }
        let file = file.expect("stream_pictures STREAM.h264 WAY");
        let way = way.unwrap_or_else(|| "gpu".into());
        let mut frames = frames(&std::fs::read(&file).expect("read the stream"));
        frames.truncate(most);
        let kinds: &[Kind] = if way == "software" { &[] } else { Kind::platform() };
        let mut decoder = Auto::trying(kinds).expect("openh264");
        if way == "gpu" {
            decoder = decoder.on_gpu();
        }

        with_windows(window, |open| {
            if comparing {
                decoder.start();
                compare(open, &mut decoder, &frames);
            } else {
                play(open, decoder, frames, &way, fps, seconds);
            }
        });
    }

    fn play(
        open: &dyn Fn() -> Video,
        mut decoder: Auto,
        frames: Vec<VideoFrame>,
        way: &str,
        fps: f64,
        seconds: f64,
    ) {
        let mut video = open();
        video.set_vsync(false);

        type Mail = (Mutex<(Option<(Picture, Instant)>, Vec<Duration>, bool)>, Condvar);
        let mail: Arc<Mail> = Arc::default();
        let post = {
            let mail = Arc::clone(&mail);
            move |picture, took: Duration| {
                let mut all = mail.0.lock().expect("the mail");
                all.0 = Some((picture, Instant::now() - took));
                all.1.push(took);
                drop(all);
                mail.1.notify_all();
            }
        };
        decoder.deliver(Arc::new(post.clone()));
        // The codec starts with the first key frame, which is not what is measured.
        decoder.start();
        let _ = decoder.decode(&frames[0]);
        std::thread::sleep(Duration::from_millis(200));
        let before = (cpu_time(), services());
        let begun = Instant::now();
        let decodes = {
            let mail = Arc::clone(&mail);
            std::thread::spawn(move || {
                let (mut failed, mut count) = (0, 0u32);
                for frame in frames.iter().cycle().take((seconds * fps) as usize) {
                    let due = begun + Duration::from_secs_f64(f64::from(count) / fps);
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    let came = Instant::now();
                    match decoder.decode(frame) {
                        Ok(Some(picture)) => post(picture, came.elapsed()),
                        Ok(None) => {}
                        Err(why) => {
                            failed += 1;
                            eprintln!("frame {count}: {why}");
                        }
                    }
                    count += 1;
                }
                std::thread::sleep(Duration::from_millis(100));
                mail.0.lock().expect("the mail").2 = true;
                mail.1.notify_all();
                (count, failed, decoder.name())
            })
        };
        let mut drawn = Vec::new();
        loop {
            let mut all = mail.0.lock().expect("the mail");
            while all.0.is_none() && !all.2 {
                all = mail.1.wait(all).expect("the mail");
            }
            let Some((picture, came)) = all.0.take() else { break };
            drop(all);
            put(&mut video, &picture);
            video.show();
            drawn.push(came.elapsed());
        }
        let (count, failed, name) = decodes.join().expect("the decoder");
        let ms = |time: Duration| time.as_secs_f64() * 1000.0;
        let each = |time: Duration| ms(time) / f64::from(count);
        let mut delays = std::mem::take(&mut mail.0.lock().expect("the mail").1);
        let say = |what: &str, all: &mut Vec<Duration>| {
            all.sort();
            let mean = ms(all.iter().sum()) / all.len().max(1) as f64;
            let most = all.get(all.len() * 99 / 100).copied().unwrap_or_default();
            print!("  {what} {mean:.1} ms (99%: {:.1})", ms(most));
        };
        let after = services();
        let media: Vec<(String, Duration)> = after
            .into_iter()
            .map(|(name, time)| {
                let was = before.1.get(&name).copied().unwrap_or_default();
                (name, time.saturating_sub(was))
            })
            .filter(|(_, time)| !time.is_zero())
            .collect();
        print!(
            "{way:<9} {name:<11} CPU a frame: app {:.2} ms, services {:.2} ms",
            each(cpu_time() - before.0),
            each(media.iter().map(|(_, time)| *time).sum())
        );
        say("decoded", &mut delays);
        say("drawn", &mut drawn);
        println!(
            "  {count} frames, {} pictures, {} drawn, {failed} failed, {:.1} s",
            delays.len(),
            drawn.len(),
            begun.elapsed().as_secs_f64()
        );
        for (name, time) in media {
            println!("    {name}: {:.2} ms a frame", each(time));
        }
    }
}
