//! Sound through `cpal`. The game's samples go into a ring, and the device's callback takes them
//! out. Neither side waits for the other.

use std::sync::Arc;
use std::sync::atomic::{AtomicI16, AtomicU64, AtomicUsize, Ordering::*};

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

/// Samples on their way to the device. One thread puts them in, and one takes them out.
struct Ring {
    samples: Box<[AtomicI16]>,
    put: AtomicUsize,
    taken: AtomicUsize,
    /// How many samples the device takes at once.
    period: AtomicUsize,
    /// How many times there were too few.
    short: AtomicU64,
}

impl Ring {
    fn new() -> Self {
        Self {
            samples: (0..16384).map(|_| AtomicI16::new(0)).collect(),
            put: AtomicUsize::new(0),
            taken: AtomicUsize::new(0),
            period: AtomicUsize::new(PERIOD as usize),
            short: AtomicU64::new(0),
        }
    }

    fn len(&self) -> usize {
        self.put.load(Acquire).wrapping_sub(self.taken.load(Acquire))
    }

    /// Puts a sample in, or drops it when there is no room.
    fn put(&self, sample: i16) {
        let at = self.put.load(Relaxed);
        if self.len() < self.samples.len() {
            self.samples[at % self.samples.len()].store(sample, Relaxed);
            self.put.store(at.wrapping_add(1), Release);
        }
    }

    fn take(&self) -> Option<i16> {
        let at = self.taken.load(Relaxed);
        if at == self.put.load(Acquire) {
            return None;
        }
        let sample = self.samples[at % self.samples.len()].load(Relaxed);
        self.taken.store(at.wrapping_add(1), Release);
        Some(sample)
    }
}

/// Changes the rate of samples, between each two of them in a straight line.
struct Resampler {
    last: f64,
    /// Where the next sample out is, after the last one in.
    at: f64,
}

impl Resampler {
    /// `step` is how many samples in there are for each one out.
    fn run(&mut self, samples: &[i16], step: f64, mut put: impl FnMut(f64)) {
        for &sample in samples {
            let sample = f64::from(sample);
            while self.at < 1.0 {
                put(self.last + (sample - self.last) * self.at);
                self.at += step;
            }
            self.at -= 1.0;
            self.last = sample;
        }
    }
}

/// An open sound device. It closes when this is dropped.
pub struct Audio {
    stream: cpal::Stream,
    ring: Arc<Ring>,
    /// The rate of the game's sound, and the device's.
    from: f64,
    rate: f64,
    resampler: Resampler,
    volume: f64,
}

impl Audio {
    /// Opens the default device of the first sound system that has one.
    /// `from` is the rate of the game's sound, which has one channel. The volume is from 0 to
    /// 100.
    pub fn open(from: u32, volume: u8) -> Result<Self, String> {
        let first = cpal::default_host();
        let id = first.id();
        let others = cpal::available_hosts().into_iter().filter(|other| *other != id);
        let mut why = Vec::new();
        for host in std::iter::once(first).chain(others.filter_map(|h| cpal::host_from_id(h).ok()))
        {
            let ring = Arc::new(Ring::new());
            match open_on(&host, &ring) {
                Ok((stream, rate)) => {
                    log::info!(target: "audio", "{}, {rate} Hz", host.id().name());
                    return Ok(Self {
                        stream,
                        ring,
                        from: f64::from(from),
                        rate: f64::from(rate),
                        resampler: Resampler { last: 0.0, at: 0.0 },
                        volume: f64::from(volume) / 100.0,
                    });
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
        let (ring, volume) = (&self.ring, self.volume);
        self.resampler.run(samples, step, |sample| ring.put((sample * volume) as i16));
    }

    /// Sets the volume, from 0 to 100.
    pub fn set_volume(&mut self, volume: u8) {
        self.volume = f64::from(volume) / 100.0;
    }

    /// Stops or goes on, so that a paused game does not keep the device busy.
    pub fn pause(&self, paused: bool) {
        // A device that cannot pause plays silence.
        let _ = if paused { self.stream.pause() } else { self.stream.play() };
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

fn build<T: SizedSample + FromSample<i16>>(
    device: &cpal::Device,
    config: StreamConfig,
    ring: Arc<Ring>,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let mut started = false;
    device.build_output_stream(
        config,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            let period = out.len() / channels;
            ring.period.store(period, Relaxed);
            // It starts, and starts again, only when there is enough to go on.
            started = started && ring.len() >= period || ring.len() >= period + READY / 2;
            for frame in out.chunks_mut(channels) {
                let sample = if started { ring.take() } else { None };
                frame.fill(T::from_sample(sample.unwrap_or(0)));
            }
            if started && ring.len() == 0 {
                started = false;
                ring.short.fetch_add(1, Relaxed);
            }
        },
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
            (0..20_000).for_each(|i| ring.put((i % 1000) as i16));
            assert_eq!(ring.len(), 16384);
            assert!((0..16384).all(|i| ring.take() == Some((i % 1000) as i16)));
            assert_eq!(ring.take(), None);
        }
    }

    #[test]
    fn a_resampler_makes_the_samples_that_the_rates_ask_for() {
        for (step, expected) in [(1.0, 48_000), (48.0 / 44.1, 44_100), (0.5, 96_000)] {
            let mut resampler = Resampler { last: 0.0, at: 0.0 };
            let mut count = 0;
            for _ in 0..480 {
                resampler.run(&[700; 100], step, |_| count += 1);
            }
            assert!(i32::abs_diff(count, expected) <= 2, "{step}: {count}");
        }
    }
}
