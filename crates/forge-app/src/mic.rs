//! **The microphone**: one channel at 48 kHz, through PulseAudio or PipeWire on Linux
//! (`forge-pulse`), AAudio on Android, and `cpal` elsewhere and where there is no server.
//!
//! Nothing is opened before [`Mic::open`], and the device is let go when the [`Mic`] is dropped.
//! Its samples come on a thread of the sound system's, which must not be held up.
//!
//! **Echo.** What the speakers play comes back through a microphone beside them. Where the system
//! has an echo canceller's source it is preferred to the default ([`Mic::echo_cancelled`]):
//! PulseAudio's and PipeWire's `module-echo-cancel`. On Android the sound is asked for as a call's,
//! which phones take the echo out of. Elsewhere it is as the device gives it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(target_os = "android"))]
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

/// The samples of each second that a [`Mic`] gives.
pub const RATE: u32 = 48_000;
/// How many samples are asked for at once: 10 ms.
#[cfg(target_os = "linux")]
const PIECE: u32 = RATE / 100;

/// A microphone to choose from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MicInfo {
    /// What [`Mic::open`] knows it by; the same the next time.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// The microphones there are. The system may take a moment to say, so it is not asked on the
/// window's thread. Android has none to choose: it takes a headset's when there is one.
#[must_use]
pub fn mics() -> Vec<MicInfo> {
    #[cfg(target_os = "android")]
    return Vec::new();
    #[cfg(not(target_os = "android"))]
    devices()
}

#[cfg(not(target_os = "android"))]
fn devices() -> Vec<MicInfo> {
    #[cfg(target_os = "linux")]
    if let Ok(sources) = forge_pulse::record::sources() {
        return sources
            .into_iter()
            .map(|source| MicInfo { id: source.name, name: source.description })
            .collect();
    }
    let Ok(devices) = cpal::default_host().input_devices() else { return Vec::new() };
    devices
        .filter_map(|device| {
            let id = device.id().ok()?.to_string();
            let name = device.description().map_or_else(|_| id.clone(), |d| d.name().to_owned());
            Some(MicInfo { id, name })
        })
        .collect()
}

/// What keeps the device open.
enum Input {
    #[cfg(target_os = "linux")]
    Pulse(forge_pulse::record::Recording),
    #[cfg(not(target_os = "android"))]
    Cpal { _stream: cpal::Stream, gone: Arc<AtomicBool> },
    #[cfg(target_os = "android")]
    AAudio(android::Recording),
}

/// An open microphone. It closes when this is dropped.
pub struct Mic {
    input: Input,
    echo_cancelled: bool,
}

impl Mic {
    /// Opens a microphone by its [`MicInfo::id`], or the system's own choice where `id` is empty.
    /// `take` gets the samples.
    ///
    /// # Errors
    /// There is none, or the system did not let it be opened.
    pub fn open(id: &str, take: impl FnMut(&[i16]) + Send + 'static) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        if let Ok(sources) = forge_pulse::record::sources() {
            if sources.is_empty() {
                return Err("no microphone was found".to_owned());
            }
            let chosen = if id.is_empty() {
                sources.iter().find(|source| source.echo_cancelled)
            } else {
                Some(sources.iter().find(|s| s.name == id).ok_or("it is not connected")?)
            };
            let name = chosen.map(|source| source.name.as_str());
            log::info!(target: "audio", "microphone: {}", name.unwrap_or("the server's default"));
            return Ok(Self {
                input: Input::Pulse(forge_pulse::record::Recording::open(RATE, PIECE, name, take)?),
                echo_cancelled: chosen.is_some_and(|source| source.echo_cancelled),
            });
        }
        #[cfg(target_os = "android")]
        {
            let _ = id;
            let echo_cancelled = android::cancels_echo();
            Ok(Self { input: Input::AAudio(android::Recording::open(take)?), echo_cancelled })
        }
        #[cfg(not(target_os = "android"))]
        {
            let host = cpal::default_host();
            let device = if id.is_empty() {
                host.default_input_device().ok_or("no microphone was found")?
            } else {
                let id = id.parse().map_err(|_| "it is not connected")?;
                host.device_by_id(&id).ok_or("it is not connected")?
            };
            let (stream, gone) = open_on(&device, take)?;
            Ok(Self { input: Input::Cpal { _stream: stream, gone }, echo_cancelled: false })
        }
    }

    /// Whether the system takes the speakers' sound out of it.
    #[must_use]
    pub fn echo_cancelled(&self) -> bool {
        self.echo_cancelled
    }

    /// Whether the device went away, or the system closed it: nothing more comes.
    #[must_use]
    pub fn is_gone(&self) -> bool {
        match &self.input {
            #[cfg(target_os = "linux")]
            Input::Pulse(recording) => recording.is_gone(),
            #[cfg(not(target_os = "android"))]
            Input::Cpal { gone, .. } => gone.load(Relaxed),
            #[cfg(target_os = "android")]
            Input::AAudio(recording) => recording.is_gone(),
        }
    }
}

#[cfg(target_os = "android")]
mod android {
    //! AAudio, which `cpal` opens without saying what the sound is for.
    #![allow(unsafe_code, reason = "AAudio lends its samples as a pointer")]

    use super::{Arc, AtomicBool, RATE, Relaxed};
    use ndk::audio::{
        AudioCallbackResult, AudioDirection, AudioFormat, AudioInputPreset, AudioStream,
        AudioStreamBuilder,
    };

    /// The microphone, as for a call.
    pub(super) struct Recording {
        stream: AudioStream,
        gone: Arc<AtomicBool>,
    }

    // SAFETY: AAudio's functions can be called from any thread, one at a time, and this has the
    // only handle.
    unsafe impl Send for Recording {}

    impl Recording {
        pub(super) fn open(mut take: impl FnMut(&[i16]) + Send + 'static) -> Result<Self, String> {
            let gone = Arc::<AtomicBool>::default();
            let ended = gone.clone();
            let stream = AudioStreamBuilder::new()
                .map_err(|e| e.to_string())?
                .direction(AudioDirection::Input)
                .input_preset(AudioInputPreset::VoiceCommunication)
                .format(AudioFormat::PCM_I16)
                .channel_count(1)
                .sample_rate(RATE as i32)
                .data_callback(Box::new(move |_, data, frames| {
                    let frames = usize::try_from(frames).unwrap_or(0);
                    if !data.is_null() && frames > 0 {
                        // SAFETY: AAudio lends this many frames of the asked format, which has
                        // one channel, for the time of the call.
                        take(unsafe { std::slice::from_raw_parts(data.cast(), frames) });
                    }
                    AudioCallbackResult::Continue
                }))
                .error_callback(Box::new(move |_, e| {
                    log::warn!(target: "audio", "microphone: {e}");
                    ended.store(true, Relaxed);
                }))
                .open_stream()
                .map_err(|e| e.to_string())?;
            let (format, rate) = (stream.format(), stream.sample_rate());
            if format != AudioFormat::PCM_I16 || rate != RATE as i32 || stream.channel_count() != 1
            {
                return Err(format!("the system gives {format:?} at {rate}"));
            }
            stream.request_start().map_err(|e| e.to_string())?;
            Ok(Self { stream, gone })
        }

        pub(super) fn is_gone(&self) -> bool {
            self.gone.load(Relaxed)
        }
    }

    impl Drop for Recording {
        fn drop(&mut self) {
            let _ = self.stream.request_stop();
        }
    }

    /// Whether the phone has an echo canceller, which it then uses for a call's sound.
    pub(super) fn cancels_echo() -> bool {
        crate::standalone::documents::call("the echo canceller", |env, _| {
            let class = "android/media/audiofx/AcousticEchoCanceler";
            env.call_static_method(class, "isAvailable", "()Z", &[])?.z()
        })
        .unwrap_or(false)
    }
}

#[cfg(not(target_os = "android"))]
fn open_on(
    device: &cpal::Device,
    take: impl FnMut(&[i16]) + Send + 'static,
) -> Result<(cpal::Stream, Arc<AtomicBool>), String> {
    let config = device.default_input_config().map_err(|e| e.to_string())?;
    let format = config.sample_format();
    let config = StreamConfig {
        channels: config.channels(),
        sample_rate: config.sample_rate(),
        buffer_size: cpal::BufferSize::Default,
    };
    let gone = Arc::<AtomicBool>::default();
    let ended = gone.clone();
    let stream = match format {
        SampleFormat::I16 => build::<i16>(device, config, ended, take),
        SampleFormat::F32 => build::<f32>(device, config, ended, take),
        SampleFormat::I32 => build::<i32>(device, config, ended, take),
        SampleFormat::U8 => build::<u8>(device, config, ended, take),
        other => return Err(format!("its samples are {other}, which are not read")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, gone))
}

#[cfg(not(target_os = "android"))]
fn build<T: SizedSample>(
    device: &cpal::Device,
    config: StreamConfig,
    gone: Arc<AtomicBool>,
    mut take: impl FnMut(&[i16]) + Send + 'static,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let mut one = OneChannel::new(config.channels, config.sample_rate);
    let mut out = Vec::new();
    device.build_input_stream::<T, _, _>(
        config,
        move |samples, _| {
            out.clear();
            one.run(samples.iter().map(|&s| cpal::Sample::to_sample::<f32>(s)), &mut out);
            take(&out);
        },
        move |e| {
            log::warn!(target: "audio", "microphone: {e}");
            if matches!(
                e.kind(),
                cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated
            ) {
                gone.store(true, Relaxed);
            }
        },
        None,
    )
}

/// A device's channels made one, at [`RATE`], in a straight line between each two samples.
#[cfg_attr(target_os = "android", allow(dead_code))]
struct OneChannel {
    channels: usize,
    /// How many samples of the device's there are for one here.
    step: f32,
    sum: f32,
    summed: usize,
    last: f32,
    at: f32,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl OneChannel {
    fn new(channels: u16, rate: u32) -> Self {
        let step = rate as f32 / RATE as f32;
        Self {
            channels: usize::from(channels.max(1)),
            step,
            sum: 0.0,
            summed: 0,
            last: 0.0,
            at: 0.0,
        }
    }

    fn run(&mut self, samples: impl Iterator<Item = f32>, out: &mut Vec<i16>) {
        for sample in samples {
            self.sum += sample;
            self.summed += 1;
            if self.summed < self.channels {
                continue;
            }
            let now = self.sum / self.channels as f32;
            (self.sum, self.summed) = (0.0, 0);
            while self.at < 1.0 {
                let v = self.last + (now - self.last) * self.at;
                out.push((v * 32767.0).clamp(-32768.0, 32767.0) as i16);
                self.at += self.step;
            }
            self.at -= 1.0;
            self.last = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_devices_channels_and_rate_become_one_channel_at_48_khz() {
        for (channels, rate) in [(1u16, 48_000u32), (2, 44_100), (4, 16_000), (2, 96_000)] {
            let mut one = OneChannel::new(channels, rate);
            let mut out = Vec::new();
            // A second of 440 Hz, in pieces that cut frames apart.
            let samples: Vec<f32> = (0..rate as usize * usize::from(channels))
                .map(|i| {
                    let t = (i / usize::from(channels)) as f32 / rate as f32;
                    0.5 * (std::f32::consts::TAU * 440.0 * t).sin()
                })
                .collect();
            for piece in samples.chunks(1001) {
                one.run(piece.iter().copied(), &mut out);
            }
            assert!(out.len().abs_diff(RATE as usize) <= 2, "{channels} at {rate}: {}", out.len());
            let rises = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
            assert!(rises.abs_diff(440) <= 1, "{channels} at {rate}: {rises}");
        }
    }
}
