//! Sound through a PulseAudio server or PipeWire on Linux (`forge-pulse`), and through `cpal`
//! elsewhere and where there is no server. The game's samples go into a ring, and the device's
//! callback takes them out. Neither side waits for the other.
//!
//! A stepped console's sound is given to the app after each frame ([`Audio::play`]), and the
//! app keeps the ring as full as it should be by playing it a little faster or slower. A console
//! that runs by itself pushes its sound from its own thread instead ([`SoundFeed`]), and keeps
//! to the device's pace: the device's clock is its sound's, and nothing is played faster.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

/// The rate that the device is asked for.
const RATE: u32 = 48_000;
/// How many frames of sound the device is asked to take at once.
const PERIOD: u32 = 512;
/// How much sound is kept ready: this many frames of a game, besides what the device takes.
const READY: usize = 2 * RATE as usize / 60;
/// How much the speed of the sound can change to keep to that. Nobody hears this much.
const MOST: f64 = 0.005;

/// A sample for each side: left and right. They are the same for sound with one channel.
type Sample = [i16; 2];

/// Cache-line-aligned wrapper preventing false sharing between producer (`put`) and consumer
/// (`taken`) ring indices across cores.
#[repr(align(64))]
struct CachePadded<T>(T);

/// Samples on their way to the device. One thread puts them in, and one takes them out. Both
/// sides of a sample are one number, so that they always stay together.
struct Ring {
    samples: Box<[AtomicU32]>,
    put: CachePadded<AtomicUsize>,
    taken: CachePadded<AtomicUsize>,
    /// How many samples the device takes at once.
    period: AtomicUsize,
    /// How many times there were too few.
    short: AtomicU64,
    /// The volume of what a [`SoundFeed`] pushes, from 0 to 1, as the bits of an `f32`.
    volume: AtomicU32,
    /// Told whenever the device has taken samples, for a [`SoundFeed`].
    drained: RwLock<Option<Drained>>,
}

/// What a [`SoundFeed`]'s console is told when the device has taken samples.
type Drained = Arc<dyn Fn() + Send + Sync>;

impl Ring {
    fn new() -> Self {
        Self {
            samples: (0..16384).map(|_| AtomicU32::new(0)).collect(),
            put: CachePadded(AtomicUsize::new(0)),
            taken: CachePadded(AtomicUsize::new(0)),
            period: AtomicUsize::new(PERIOD as usize),
            short: AtomicU64::new(0),
            volume: AtomicU32::new(1.0f32.to_bits()),
            drained: RwLock::new(None),
        }
    }

    /// Tells the console of a [`SoundFeed`] that the device has taken samples. It never waits:
    /// while the console changes what is told, this time nobody is.
    fn tell_drained(&self) {
        if let Ok(drained) = self.drained.try_read()
            && let Some(drained) = drained.as_ref()
        {
            drained();
        }
    }

    fn len(&self) -> usize {
        self.put.0.load(Acquire).wrapping_sub(self.taken.0.load(Acquire))
    }

    /// Batches multiple sample writes and publishes `put` with a single `Release` store.
    fn put_batch(&self, f: impl FnOnce(&mut RingWriter<'_>)) {
        let cap = self.samples.len();
        let mask = cap - 1;
        let put = self.put.0.load(Relaxed);
        let taken = self.taken.0.load(Acquire);
        let mut writer = RingWriter { samples: &self.samples, mask, cap, put, taken };
        f(&mut writer);
        if writer.put != put {
            self.put.0.store(writer.put, Release);
        }
    }

    /// Batches multiple sample reads and publishes `taken` with a single `Release` store.
    fn take_batch(&self, f: impl FnOnce(&mut RingReader<'_>)) -> usize {
        let cap = self.samples.len();
        let mask = cap - 1;
        let taken = self.taken.0.load(Relaxed);
        let put = self.put.0.load(Acquire);
        let mut reader = RingReader { samples: &self.samples, mask, taken, put };
        f(&mut reader);
        if reader.taken != taken {
            self.taken.0.store(reader.taken, Release);
        }
        put.wrapping_sub(reader.taken)
    }

    #[cfg(test)]
    fn put(&self, sample: Sample) {
        self.put_batch(|w| w.push(sample));
    }

    #[cfg(test)]
    fn take(&self) -> Option<Sample> {
        let mut out = None;
        self.take_batch(|r| out = r.pop());
        out
    }
}

struct RingWriter<'a> {
    samples: &'a [AtomicU32],
    mask: usize,
    cap: usize,
    put: usize,
    taken: usize,
}

impl RingWriter<'_> {
    #[inline]
    fn push(&mut self, [left, right]: Sample) {
        if self.put.wrapping_sub(self.taken) < self.cap {
            let sample = u32::from(left as u16) << 16 | u32::from(right as u16);
            self.samples[self.put & self.mask].store(sample, Relaxed);
            self.put = self.put.wrapping_add(1);
        }
    }
}

struct RingReader<'a> {
    samples: &'a [AtomicU32],
    mask: usize,
    taken: usize,
    put: usize,
}

impl RingReader<'_> {
    #[inline]
    fn pop(&mut self) -> Option<Sample> {
        if self.taken == self.put {
            return None;
        }
        let sample = self.samples[self.taken & self.mask].load(Relaxed);
        self.taken = self.taken.wrapping_add(1);
        Some([(sample >> 16) as u16 as i16, sample as u16 as i16])
    }
}

/// Changes the rate of samples, between each two of them in a straight line.
struct Resampler {
    last: [f64; 2],
    /// Where the next sample out is, after the last one in.
    at: f64,
}

impl Resampler {
    /// `step` is how many samples in there are for each one out.
    fn run(
        &mut self,
        samples: impl Iterator<Item = Sample>,
        step: f64,
        mut put: impl FnMut([f64; 2]),
    ) {
        for sample in samples {
            let sample = sample.map(f64::from);
            while self.at < 1.0 {
                put([0, 1].map(|i| self.last[i] + (sample[i] - self.last[i]) * self.at));
                self.at += step;
            }
            self.at -= 1.0;
            self.last = sample;
        }
    }
}

/// What takes the samples to the device.
enum Output {
    #[cfg(target_os = "linux")]
    Pulse(forge_pulse::Stream),
    Cpal(cpal::Stream),
}

/// An open sound device. It closes when this is dropped.
pub struct Audio {
    output: Output,
    ring: Arc<Ring>,
    /// The rate of the game's sound, and the device's.
    from: f64,
    rate: f64,
    resampler: Resampler,
    volume: f64,
    /// Whether the game's sound has a left and a right side.
    stereo: bool,
}

impl Audio {
    /// Opens the default device of the first sound system that has one.
    /// `from` is the rate of the game's sound, which has one channel. The volume is from 0 to
    /// 100.
    pub fn open(from: u32, volume: u8) -> Result<Self, String> {
        Self::open_any(from.into(), volume, false)
    }

    /// Opens it for sound that has a left and a right side, whose samples come in turn. `from` is
    /// how many each side has in a second, which need not be a whole number.
    pub fn open_stereo(from: f64, volume: u8) -> Result<Self, String> {
        Self::open_any(from, volume, true)
    }

    fn open_any(from: f64, volume: u8, stereo: bool) -> Result<Self, String> {
        let opened = |name: &str, output: Output, ring: Arc<Ring>, rate: u32| {
            log::info!(target: "audio", "{name}, {rate} Hz");
            ring.volume.store((f32::from(volume) / 100.0).to_bits(), Relaxed);
            Self {
                output,
                ring,
                from,
                rate: f64::from(rate),
                resampler: Resampler { last: [0.0; 2], at: 0.0 },
                volume: f64::from(volume) / 100.0,
                stereo,
            }
        };
        let mut why = Vec::new();
        #[cfg(target_os = "linux")]
        {
            let ring = Arc::new(Ring::new());
            match forge_pulse::Stream::open(RATE, Some(PERIOD), filler(2, ring.clone())) {
                Ok(stream) => return Ok(opened("PulseAudio", Output::Pulse(stream), ring, RATE)),
                Err(e) => why.push(format!("PulseAudio: {e}")),
            }
        }
        let first = cpal::default_host();
        let id = first.id();
        let others = cpal::available_hosts().into_iter().filter(|other| *other != id);
        for host in std::iter::once(first).chain(others.filter_map(|h| cpal::host_from_id(h).ok()))
        {
            let ring = Arc::new(Ring::new());
            match open_on(&host, &ring) {
                Ok((stream, rate)) => {
                    return Ok(opened(host.id().name(), Output::Cpal(stream), ring, rate));
                }
                Err(e) => why.push(format!("{}: {e}", host.id().name())),
            }
        }
        Err(why.join("; "))
    }

    /// Plays a frame's samples. It is a little faster when too much is ready, and slower when too
    /// little is.
    pub fn play(&mut self, samples: &[i16]) {
        let ready =
            self.ring.period.load(Relaxed) as f64 + READY as f64 * self.rate / f64::from(RATE);
        let off = (self.ring.len() as f64 - ready) / ready;
        let step = self.from / self.rate * (1.0 + off.clamp(-1.0, 1.0) * MOST);
        let (ring, volume, stereo, resampler) =
            (&self.ring, self.volume, self.stereo, &mut self.resampler);
        ring.put_batch(|writer| {
            let put = |sample: [f64; 2]| writer.push(sample.map(|side| (side * volume) as i16));
            if stereo {
                resampler.run(samples.as_chunks::<2>().0.iter().copied(), step, put);
            } else {
                resampler.run(samples.iter().map(|&sample| [sample; 2]), step, put);
            }
        });
    }

    /// Sets the volume, from 0 to 100.
    pub fn set_volume(&mut self, volume: u8) {
        self.volume = f64::from(volume) / 100.0;
        self.ring.volume.store((self.volume as f32).to_bits(), Relaxed);
    }

    /// **Where a console that runs by itself pushes its sound,** from its own thread, at the rate
    /// of sound that the device was opened for. Nothing should be given to [`Audio::play`] then.
    /// The volume and the pause are still the app's.
    #[must_use]
    pub fn feed(&self) -> SoundFeed {
        SoundFeed {
            inner: FeedInner::Ring {
                ring: self.ring.clone(),
                step: self.from / self.rate,
                stereo: self.stereo,
                resampler: Arc::new(Mutex::new(Resampler { last: [0.0; 2], at: 0.0 })),
            },
        }
    }

    /// Stops or goes on, so that a paused game does not keep the device busy.
    pub fn pause(&self, paused: bool) {
        // A device that cannot pause plays silence.
        match &self.output {
            #[cfg(target_os = "linux")]
            Output::Pulse(stream) => drop(stream.pause(paused)),
            Output::Cpal(stream) if paused => drop(stream.pause()),
            Output::Cpal(stream) => drop(stream.play()),
        }
    }

    /// How many times the device did not get enough.
    pub fn short(&self) -> u64 {
        self.ring.short.load(Relaxed)
    }
}

fn rank(format: SampleFormat) -> u8 {
    match format {
        SampleFormat::I16 => 3,
        SampleFormat::F32 => 2,
        SampleFormat::I32 => 1,
        _ => 0,
    }
}

fn open_on(host: &cpal::Host, ring: &Arc<Ring>) -> Result<(cpal::Stream, u32), String> {
    let device = host.default_output_device().ok_or("no device")?;
    let offers = device.supported_output_configs().map_err(|e| e.to_string())?;
    let (channels, rate, format) = offers
        .filter(|o| o.channels() > 0 && rank(o.sample_format()) > 0)
        .map(|o| {
            let rate = RATE.clamp(o.min_sample_rate(), o.max_sample_rate());
            (o.channels(), rate, o.sample_format())
        })
        .min_by_key(|&(channels, rate, format)| {
            (rate.abs_diff(RATE), channels.abs_diff(2), 3 - rank(format))
        })
        .ok_or("no format that can be used")?;
    let mut result = Err("no stream".to_owned());
    for buffer_size in [cpal::BufferSize::Fixed(PERIOD), cpal::BufferSize::Default] {
        let config = StreamConfig { channels, sample_rate: rate, buffer_size };
        let ring = ring.clone();
        let built = match format {
            SampleFormat::I16 => build::<i16>(&device, config, ring),
            SampleFormat::F32 => build::<f32>(&device, config, ring),
            _ => build::<i32>(&device, config, ring),
        };
        result = built.map_err(|e| e.to_string());
        if result.is_ok() {
            break;
        }
    }
    let stream = result?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, rate))
}

/// Gives a sample to all of a device's channels: left and right in turn, or both together when
/// there is only one.
fn spread<T: SizedSample + FromSample<i16>>([left, right]: Sample, channels: &mut [T]) {
    if let [only] = channels {
        *only = T::from_sample(left.midpoint(right));
        return;
    }
    for (i, channel) in channels.iter_mut().enumerate() {
        *channel = T::from_sample(if i % 2 == 0 { left } else { right });
    }
}

/// Makes what fills the device's buffers from the ring, with silence where there is too little.
fn filler<T: SizedSample + FromSample<i16>>(
    channels: usize,
    ring: Arc<Ring>,
) -> impl FnMut(&mut [T]) + Send + 'static {
    let mut started = false;
    move |out| {
        let period = out.len() / channels;
        ring.period.store(period, Relaxed);
        let queued = ring.len();
        if !started {
            // It starts, and starts again after a shortfall, only when there is enough to go on.
            if queued >= period + READY / 2 {
                started = true;
            } else {
                for frame in out.chunks_mut(channels) {
                    spread([0, 0], frame);
                }
                ring.tell_drained();
                return;
            }
        }
        if queued >= period {
            // A full period is ready: draining down to zero remaining frames is not an underrun.
            ring.take_batch(|reader| {
                for frame in out.chunks_mut(channels) {
                    spread(reader.pop().unwrap_or_default(), frame);
                }
            });
        } else {
            // Genuine shortfall: drain any remaining samples with a short linear fade to zero so
            // underruns do not produce a hard full-period click, then re-arm until refilled.
            let avail = queued.min(period);
            let fade_len = avail.min(32);
            let fade_start = avail - fade_len;
            ring.take_batch(|reader| {
                for (idx, frame) in out.chunks_mut(channels).enumerate() {
                    let sample = if idx < avail {
                        let s = reader.pop().unwrap_or_default();
                        if fade_len > 0 && idx >= fade_start {
                            let rem = (avail - idx) as i32;
                            let denom = (fade_len + 1) as i32;
                            [
                                ((i32::from(s[0]) * rem) / denom) as i16,
                                ((i32::from(s[1]) * rem) / denom) as i16,
                            ]
                        } else {
                            s
                        }
                    } else {
                        [0, 0]
                    };
                    spread(sample, frame);
                }
            });
            started = false;
            ring.short.fetch_add(1, Relaxed);
        }
        ring.tell_drained();
    }
}

/// **External sound sink** for bridging a live (`Pace::Own`) core across FFI (`forge-c`) directly
/// into a host's [`SoundFeed`] without intermediate buffering.
pub trait SoundSink: Send + Sync {
    /// Pushes interleaved stereo `i16` samples into the host's audio ring.
    fn push(&self, samples: &[i16]);
    /// How many console frames are currently queued.
    fn queued(&self) -> usize;
    /// How many console frames the host audio device consumes per period.
    fn period(&self) -> usize;
    /// Total queue capacity in console frames.
    fn capacity(&self) -> usize;
    /// Registers a drain callback invoked when the audio device consumes samples.
    fn on_drained(&self, drained: Arc<dyn Fn() + Send + Sync>);
}

#[derive(Clone)]
enum FeedInner {
    Ring { ring: Arc<Ring>, step: f64, stereo: bool, resampler: Arc<Mutex<Resampler>> },
    Sink(Arc<dyn SoundSink>),
}

/// **Where a console that runs by itself pushes its sound** ([`Audio::feed`]): stereo frames,
/// left and right in turn, at the console's rate of sound. It is changed to the device's rate at
/// a fixed ratio, so the console keeps to the device's clock: it pushes while [`SoundFeed::queued`]
/// is below what it wants, and waits for [`SoundFeed::on_drained`] otherwise. A frame that has no
/// room is dropped.
///
/// **Only one thread may push** (the ring has one writer). Clones share the ring, for the
/// console's other threads to ask how full it is.
#[derive(Clone)]
pub struct SoundFeed {
    inner: FeedInner,
}

impl SoundFeed {
    /// Creates a [`SoundFeed`] backed by an external [`SoundSink`] (used by `forge-c` for live cores).
    #[must_use]
    pub fn from_sink(sink: Arc<dyn SoundSink>) -> Self {
        Self { inner: FeedInner::Sink(sink) }
    }

    /// Puts samples in: left and right in turn (or one channel, for a feed of [`Audio::open`]).
    pub fn push(&self, samples: &[i16]) {
        match &self.inner {
            FeedInner::Ring { ring, step, stereo, resampler } => {
                let volume = f32::from_bits(ring.volume.load(Relaxed));
                // 1:1 stereo fast path (e.g. 48,000 Hz -> 48,000 Hz): skip the Resampler mutex
                // and f64 linear interpolation completely.
                if *stereo && (*step - 1.0).abs() < 1e-9 {
                    let vol_q15 = (volume.clamp(0.0, 1.0) * 32_768.0).round() as i32;
                    ring.put_batch(|writer| {
                        if vol_q15 >= 32_768 {
                            for &[left, right] in samples.as_chunks::<2>().0 {
                                writer.push([left, right]);
                            }
                        } else if vol_q15 <= 0 {
                            for _ in samples.as_chunks::<2>().0 {
                                writer.push([0, 0]);
                            }
                        } else {
                            for &[left, right] in samples.as_chunks::<2>().0 {
                                let l = ((i32::from(left) * vol_q15) / 32_768) as i16;
                                let r = ((i32::from(right) * vol_q15) / 32_768) as i16;
                                writer.push([l, r]);
                            }
                        }
                    });
                    return;
                }
                let volume = f64::from(volume);
                let mut resampler = resampler.lock().unwrap_or_else(PoisonError::into_inner);
                ring.put_batch(|writer| {
                    let put =
                        |sample: [f64; 2]| writer.push(sample.map(|side| (side * volume) as i16));
                    if *stereo {
                        resampler.run(samples.as_chunks::<2>().0.iter().copied(), *step, put);
                    } else {
                        resampler.run(samples.iter().map(|&sample| [sample; 2]), *step, put);
                    }
                });
            }
            FeedInner::Sink(sink) => sink.push(samples),
        }
    }

    /// How many of the console's frames of sound are pushed and not yet taken by the device.
    #[must_use]
    pub fn queued(&self) -> usize {
        match &self.inner {
            FeedInner::Ring { ring, step, .. } => (ring.len() as f64 * step).round() as usize,
            FeedInner::Sink(sink) => sink.queued(),
        }
    }

    /// How many of the console's frames of sound the device takes at once.
    #[must_use]
    pub fn period(&self) -> usize {
        match &self.inner {
            FeedInner::Ring { ring, step, .. } => {
                (ring.period.load(Relaxed) as f64 * step).round() as usize
            }
            FeedInner::Sink(sink) => sink.period(),
        }
    }

    /// The most of the console's frames of sound that fit.
    #[must_use]
    pub fn capacity(&self) -> usize {
        match &self.inner {
            FeedInner::Ring { ring, step, .. } => (ring.samples.len() as f64 * step) as usize,
            FeedInner::Sink(sink) => sink.capacity(),
        }
    }

    /// What the device's thread calls each time it has taken samples. It must return at once.
    /// It replaces what was told before.
    pub fn on_drained(&self, drained: Arc<dyn Fn() + Send + Sync>) {
        match &self.inner {
            FeedInner::Ring { ring, .. } => {
                *ring.drained.write().unwrap_or_else(PoisonError::into_inner) = Some(drained);
            }
            FeedInner::Sink(sink) => sink.on_drained(drained),
        }
    }
}

fn build<T: SizedSample + FromSample<i16>>(
    device: &cpal::Device,
    config: StreamConfig,
    ring: Arc<Ring>,
) -> Result<cpal::Stream, cpal::Error> {
    let mut fill = filler(config.channels.into(), ring);
    device.build_output_stream(
        config,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| fill(out),
        |e| log::warn!(target: "audio", "{e}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_gives_back_what_was_put_in_and_drops_what_has_no_room() {
        let ring = Ring::new();
        for _ in 0..3 {
            let sample = |i: i32| [(i % 1000) as i16, -((i % 999) as i16)];
            (0..20_000).for_each(|i| ring.put(sample(i)));
            assert_eq!(ring.len(), 16384);
            assert!((0..16384).all(|i| ring.take() == Some(sample(i))));
            assert_eq!(ring.take(), None);
        }
    }

    #[test]
    fn a_resampler_makes_the_samples_that_the_rates_ask_for() {
        for (step, expected) in [(1.0, 48_000), (48.0 / 44.1, 44_100), (0.5, 96_000)] {
            let mut resampler = Resampler { last: [0.0; 2], at: 0.0 };
            let mut count = 0;
            for _ in 0..480 {
                resampler.run([[700, -5]; 100].into_iter(), step, |_| count += 1);
            }
            assert!(i32::abs_diff(count, expected) <= 2, "{step}: {count}");
        }
    }

    #[test]
    fn a_feed_keeps_the_rate_and_says_how_full_it_is() {
        let ring = Arc::new(Ring::new());
        let feed = SoundFeed {
            inner: FeedInner::Ring {
                ring: ring.clone(),
                step: 1.0,
                stereo: true,
                resampler: Arc::new(Mutex::new(Resampler { last: [0.0; 2], at: 0.0 })),
            },
        };
        feed.push(&[100, -100].repeat(256));
        assert_eq!((feed.queued(), feed.period(), feed.capacity()), (256, 512, 16384));
        ring.volume.store(0.5f32.to_bits(), Relaxed);
        feed.push(&[100, -100]);
        assert_eq!(ring.len(), 257);
        let told = Arc::new(AtomicUsize::new(0));
        let count = told.clone();
        feed.on_drained(Arc::new(move || {
            count.fetch_add(1, Relaxed);
        }));
        let mut fill = filler::<i16>(2, ring.clone());
        let mut out = vec![0; 2 * 512];
        fill(&mut out);
        assert_eq!(told.load(Relaxed), 1);
        // Too little to start: silence, and nothing taken
        assert_eq!((out[0], ring.len()), (0, 257));
    }

    #[test]
    fn the_sides_stay_apart_and_are_put_together_only_for_one_channel() {
        let mut out = Vec::new();
        let mut resampler = Resampler { last: [0.0; 2], at: 0.0 };
        resampler.run([[1000, -2000]; 2].into_iter(), 0.5, |sample| out.push(sample));
        assert_eq!(out, [[0.0, 0.0], [500.0, -1000.0], [1000.0, -2000.0], [1000.0, -2000.0]]);

        let spread = |channels: usize| {
            let mut out = vec![0i16; channels];
            spread([1000, -2000], &mut out);
            out
        };
        assert_eq!((spread(1), spread(2)), (vec![-500], vec![1000, -2000]));
        assert_eq!(spread(4), [1000, -2000, 1000, -2000]);
    }

    #[test]
    fn a_feed_1_to_1_fast_path_preserves_samples_and_scales_volume() {
        let ring = Arc::new(Ring::new());
        let feed = SoundFeed {
            inner: FeedInner::Ring {
                ring: ring.clone(),
                step: 1.0,
                stereo: true,
                resampler: Arc::new(Mutex::new(Resampler { last: [0.0; 2], at: 0.0 })),
            },
        };
        feed.push(&[12_345, -23_456, 0, i16::MAX]);
        assert_eq!(ring.take(), Some([12_345, -23_456]));
        assert_eq!(ring.take(), Some([0, i16::MAX]));

        ring.volume.store(0.5f32.to_bits(), Relaxed);
        feed.push(&[1000, -1000]);
        assert_eq!(ring.take(), Some([500, -500]));

        ring.volume.store(0.0f32.to_bits(), Relaxed);
        feed.push(&[1000, -1000]);
        assert_eq!(ring.take(), Some([0, 0]));
    }

    #[test]
    fn filler_does_not_false_underrun_on_exact_period_and_recovers_after_real_shortfall() {
        let ring = Arc::new(Ring::new());
        let period = PERIOD as usize;
        // Prime with exactly 3 periods (1536 >= period + READY/2 = 1312).
        ring.put_batch(|w| {
            for _ in 0..(3 * period) {
                w.push([4000, -4000]);
            }
        });
        let mut fill = filler::<i16>(2, ring.clone());
        let mut out = vec![0i16; 2 * period];

        // Drain all 3 full periods; the third ends at remaining == 0 with zero underruns.
        for _ in 0..3 {
            fill(&mut out);
            assert_eq!((out[0], out[1]), (4000, -4000));
            assert_eq!((out[out.len() - 2], out[out.len() - 1]), (4000, -4000));
            assert_eq!(ring.short.load(Relaxed), 0);
        }

        // Next callback gets a full period again immediately -> still zero underruns.
        ring.put_batch(|w| {
            for _ in 0..period {
                w.push([2000, -2000]);
            }
        });
        fill(&mut out);
        assert_eq!((out[0], out[1]), (2000, -2000));
        assert_eq!(ring.short.load(Relaxed), 0);

        // Genuine shortfall: only 64 frames available (< period = 512).
        ring.put_batch(|w| {
            for _ in 0..64 {
                w.push([3200, -3200]);
            }
        });
        fill(&mut out);
        assert_eq!(ring.short.load(Relaxed), 1);
        assert_eq!((out[0], out[1]), (3200, -3200));
        // Tail fades down smoothly and remainder is silent.
        assert!(out[63 * 2].abs() < 3200 && out[63 * 2] > 0);
        assert_eq!((out[64 * 2], out[64 * 2 + 1]), (0, 0));
        assert_eq!(ring.len(), 0);
    }
}
