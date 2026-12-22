//! Plays a session's stream for a few seconds, as the app decodes it, and says what came: `probe
//! HOST:PORT SECONDS [OUT.ppm] [WIDTHxHEIGHT]`, against `emuserver-session --listen HOST:PORT`. The
//! size is the game's rectangle on the player's screen, which the session sizes the stream to. With
//! the session's `--dump-h264 FILE`, it makes a stream for the `decoders` example.

use std::net::TcpStream;
use std::time::{Duration, Instant};

use forge_stream::native::{Auto, Duplex, Hooks, READ_TIMEOUT, Socket, Stream};

fn open(addr: &str, path: &str) -> Socket {
    let tcp = TcpStream::connect(addr).expect("connect");
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(READ_TIMEOUT)).ok();
    let boxed: Box<dyn Duplex> = Box::new(tcp);
    let (socket, _) =
        tungstenite::client(format!("ws://{addr}{path}"), boxed).expect("websocket handshake");
    socket
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let addr = args.get(1).map_or("127.0.0.1:9100", String::as_str);
    let seconds: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5.0);
    let samples = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = std::sync::Arc::clone(&samples);
    let stream = Stream::start(
        open(addr, "/api/websockets"),
        open(addr, "/api/game"),
        Hooks {
            picture: Box::new(|| {}),
            sound: Box::new(move |pcm| {
                counted.fetch_add(pcm.len() as u64 / 2, std::sync::atomic::Ordering::Relaxed);
            }),
            decoder: Box::new(Auto::new().expect("a decoder")),
        },
    );
    let view = args.get(4).and_then(|s| s.split_once('x'));
    if let Some((Ok(width), Ok(height))) = view.map(|(w, h)| (w.parse(), h.parse())) {
        stream.send(&forge_stream::game::ToGame::View { width, height, pixel_ratio: 1.0 });
    }
    let started = Instant::now();
    let mut last = None;
    let mut decode_total = 0.0;
    let mut convert_total = 0.0;
    let mut decodes = 0u64;
    while started.elapsed().as_secs_f64() < seconds {
        if let Some(picture) = stream.picture() {
            decode_total += stream.measured().decode_ms;
            decodes += 1;
            let mut rgba = vec![0; (picture.width * picture.height * 4) as usize];
            let at = Instant::now();
            picture.to_rgba(&mut rgba);
            convert_total += at.elapsed().as_secs_f64() * 1000.0;
            last = Some(picture);
        }
        for event in stream.events() {
            if let forge_stream::game::FromGame::Hello { hello, shape, .. } = event {
                println!("hello: {} {}x{}", hello["emulator"]["name"], shape.width, shape.height);
            }
        }
        if started.elapsed() > Duration::from_secs(1)
            && started.elapsed() < Duration::from_millis(1100)
        {
            stream.send(&forge_stream::game::ToGame::input(0, 1 << 9, [0; 4], [0.0; 2]));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let measured = stream.measured();
    let secs = started.elapsed().as_secs_f64();
    println!(
        "{} frames in, {} pictures ({:.1} a second), {:.2} ms a decode, {} dropped, {} bytes, {:.0} sound samples a second, ended: {:?}",
        measured.client.frames,
        measured.pictures,
        measured.pictures as f64 / secs,
        decode_total / decodes.max(1) as f64,
        measured.client.dropped,
        measured.client.received_bytes,
        samples.load(std::sync::atomic::Ordering::Relaxed) as f64 / secs,
        stream.ended(),
    );
    println!("{:.2} ms a conversion to RGBA", convert_total / decodes.max(1) as f64);
    if let (Some(picture), Some(out)) = (last, args.get(3)) {
        let mut rgba = vec![0; (picture.width * picture.height * 4) as usize];
        picture.to_rgba(&mut rgba);
        let mut ppm = format!("P6 {} {} 255\n", picture.width, picture.height).into_bytes();
        for dot in rgba.as_chunks::<4>().0 {
            ppm.extend_from_slice(&dot[..3]);
        }
        std::fs::write(out, ppm).expect("write the picture");
        println!("picture {}x{} -> {out}", picture.width, picture.height);
    }
}
