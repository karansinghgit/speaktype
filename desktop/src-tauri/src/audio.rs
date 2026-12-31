//! Microphone capture with cpal.
//!
//! Each recording runs on its own thread, because a cpal stream can't be moved
//! between threads on every platform. Audio is kept in memory as mono f32 at the
//! device's rate and resampled to 16 kHz for Whisper when the recording stops.
//!
//! The device callback runs on a real-time audio thread, so it only appends
//! samples and publishes a level; the level is forwarded to `on_level` from the
//! capture thread, keeping UI work off the audio thread.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use cpal::{
    FromSample, Sample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use serde::Serialize;

use crate::LockExt;

pub const WHISPER_SAMPLE_RATE: u32 = 16_000;

/// How often the level meter is updated while recording.
const LEVEL_INTERVAL: Duration = Duration::from_millis(33);

/// If CoreAudio stops invoking the callback this long, the active device likely
/// stalled across a display/device change and needs a fresh stream.
const STREAM_STALL_TIMEOUT: Duration = Duration::from_millis(1500);

/// How often to check whether the OS default input device changed while following it.
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Minimum pause between recovery attempts if no microphone is temporarily available.
const RECOVERY_COOLDOWN: Duration = Duration::from_millis(500);

/// Seconds of audio to reserve up front, so the device callback rarely has to
/// grow the buffer during a typical dictation.
const RESERVE_SECS: usize = 30;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputDevice {
    id: String,
    name: String,
    is_default: bool,
}

pub struct Captured {
    /// Mono samples at 16 kHz.
    pub samples: Vec<f32>,
    pub duration_secs: f64,
}

pub fn list_input_devices() -> Vec<InputDevice> {
    let host = cpal::default_host();
    let default_id = host
        .default_input_device()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string());
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|device| {
            let id = device.id().ok()?.to_string();
            let name = device
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| id.clone());
            // Same filter as the macOS app: Teams installs a virtual mic that records nothing useful.
            if name.to_lowercase().contains("microsoft teams") {
                return None;
            }
            Some(InputDevice {
                is_default: default_id.as_deref() == Some(id.as_str()),
                id,
                name,
            })
        })
        .collect()
}

/// Samples shared between the device callback and the capture thread.
type Buffer = Arc<Mutex<Vec<f32>>>;

/// A running microphone capture. Dropping it without calling `finish` stops
/// the microphone and discards the audio.
pub struct Recording {
    stop_tx: Sender<()>,
    done_rx: Receiver<Captured>,
}

impl Recording {
    /// Starts recording from `device_id`, or the default input if it is empty or
    /// no longer connected. `on_level` receives the smoothed loudness (0..1) of
    /// recent audio, on the capture thread.
    pub fn start(
        device_id: &str,
        on_level: impl Fn(f32) + Send + 'static,
    ) -> Result<Recording, String> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (done_tx, done_rx) = mpsc::channel();
        let device_id = device_id.to_string();

        thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || {
                let started = Instant::now();
                let buffer = Buffer::default();
                let level = Arc::new(AtomicU32::new(NO_LEVEL));
                let mut completed_samples = Vec::new();

                let first = match open_stream(&device_id, &buffer, &level) {
                    Ok(opened) => opened,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));

                let mut active = Some(first);
                let mut last_default_check = Instant::now();
                let mut last_recovery_attempt = Instant::now() - RECOVERY_COOLDOWN;
                let following_default = device_id.is_empty();

                // Polling at half the meter's interval forwards every update
                // without visibly delaying any.
                loop {
                    match stop_rx.recv_timeout(LEVEL_INTERVAL / 2) {
                        Ok(()) => break,
                        // The Recording was dropped: nobody wants the audio.
                        Err(RecvTimeoutError::Disconnected) => return,
                        Err(RecvTimeoutError::Timeout) => {
                            let bits = level.swap(NO_LEVEL, Ordering::Relaxed);
                            if bits != NO_LEVEL {
                                on_level(f32::from_bits(bits));
                            }

                            let current_default = if following_default
                                && last_default_check.elapsed() >= DEFAULT_POLL_INTERVAL
                            {
                                last_default_check = Instant::now();
                                Some(default_input_device_id())
                            } else {
                                None
                            };

                            let should_recover = match &active {
                                None => true,
                                Some(stream) => {
                                    let since_cb = stream.health.since_last_callback();
                                    let reason = recovery_reason(
                                        stream.health.had_error.load(Ordering::Relaxed),
                                        since_cb,
                                        following_default,
                                        stream.device_id.as_deref(),
                                        current_default.as_ref().and_then(|d| d.as_deref()),
                                    );
                                    reason.is_some()
                                }
                            };

                            if should_recover
                                && last_recovery_attempt.elapsed() >= RECOVERY_COOLDOWN
                            {
                                last_recovery_attempt = Instant::now();
                                on_level(0.0);
                                if let Some(prev) = active.take() {
                                    let rate = prev.sample_rate;
                                    drop(prev);
                                    append_resampled_segment(
                                        &mut completed_samples,
                                        &mut buffer.lock_unpoisoned(),
                                        rate,
                                    );
                                }
                                match open_stream(&device_id, &buffer, &level) {
                                    Ok(reopened) => {
                                        eprintln!("[audio] recovered microphone stream");
                                        active = Some(reopened);
                                    }
                                    Err(e) => eprintln!("[audio] waiting for microphone: {e}"),
                                }
                            }
                        }
                    }
                }
                if let Some(prev) = active.take() {
                    let rate = prev.sample_rate;
                    drop(prev);
                    // The callback can't be holding the lock now that the stream is
                    // gone, and a Vec<f32> is valid even if a callback panicked.
                    append_resampled_segment(
                        &mut completed_samples,
                        &mut buffer.lock_unpoisoned(),
                        rate,
                    );
                }
                let _ = done_tx.send(Captured {
                    duration_secs: started.elapsed().as_secs_f64(),
                    samples: completed_samples,
                });
            })
            .map_err(|e| e.to_string())?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Recording { stop_tx, done_rx }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("Audio thread exited before the microphone opened".into()),
        }
    }

    /// Stops the microphone and returns the audio.
    pub fn finish(self) -> Result<Captured, String> {
        let _ = self.stop_tx.send(());
        self.done_rx
            .recv()
            .map_err(|_| "Audio thread exited unexpectedly".into())
    }
}

/// Marks the shared level as already forwarded. No real level has these bits,
/// since the meter only produces values in 0..1.
const NO_LEVEL: u32 = u32::MAX;

struct StreamHealth {
    opened_at: Instant,
    last_callback_ms: AtomicU64,
    had_error: AtomicBool,
}

impl StreamHealth {
    fn new() -> Self {
        Self {
            opened_at: Instant::now(),
            last_callback_ms: AtomicU64::new(0),
            had_error: AtomicBool::new(false),
        }
    }

    fn record_callback(&self) {
        let elapsed_ms = u64::try_from(self.opened_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_callback_ms.store(elapsed_ms, Ordering::Relaxed);
    }

    fn since_last_callback(&self) -> Duration {
        let now_ms = u64::try_from(self.opened_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last_ms = self.last_callback_ms.load(Ordering::Relaxed);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }
}

struct OpenedStream {
    _stream: cpal::Stream,
    sample_rate: u32,
    device_id: Option<String>,
    health: Arc<StreamHealth>,
}

fn default_input_device_id() -> Option<String> {
    cpal::default_host()
        .default_input_device()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string())
}

fn recovery_reason(
    had_error: bool,
    since_last_callback: Duration,
    following_default: bool,
    open_device: Option<&str>,
    observed_default: Option<&str>,
) -> Option<&'static str> {
    if had_error {
        return Some("stream error");
    }
    if since_last_callback >= STREAM_STALL_TIMEOUT {
        return Some("stream stalled");
    }
    if following_default
        && let Some(current) = observed_default
        && open_device != Some(current)
    {
        return Some("default input changed");
    }
    None
}

fn append_resampled_segment(out: &mut Vec<f32>, raw_buffer: &mut Vec<f32>, sample_rate: u32) {
    let raw = std::mem::take(raw_buffer);
    if !raw.is_empty() {
        out.extend(resample(&raw, sample_rate, WHISPER_SAMPLE_RATE));
    }
}

fn open_stream(
    device_id: &str,
    buffer: &Buffer,
    level: &Arc<AtomicU32>,
) -> Result<OpenedStream, String> {
    let host = cpal::default_host();
    let device = device_id
        .parse()
        .ok()
        .and_then(|id| host.device_by_id(&id))
        .or_else(|| host.default_input_device())
        .ok_or("No microphone found")?;
    let active_device_id = device.id().ok().map(|id| id.to_string());
    let config = device
        .default_input_config()
        .map_err(|e| format!("Microphone config: {e}"))?;
    let sample_rate = config.sample_rate();
    let channels = usize::from(config.channels()).max(1);
    let format = config.sample_format();
    let stream_config = config.config();

    buffer
        .lock_unpoisoned()
        .reserve(sample_rate as usize * RESERVE_SECS);

    let health = Arc::new(StreamHealth::new());
    let sink = Sink {
        channels,
        buffer: buffer.clone(),
        level: level.clone(),
        health: health.clone(),
        meter: LevelMeter::new(),
    };
    let stream = match format {
        SampleFormat::I8 => build::<i8>(&device, &stream_config, sink),
        SampleFormat::I16 => build::<i16>(&device, &stream_config, sink),
        SampleFormat::I32 => build::<i32>(&device, &stream_config, sink),
        SampleFormat::U8 => build::<u8>(&device, &stream_config, sink),
        SampleFormat::U16 => build::<u16>(&device, &stream_config, sink),
        SampleFormat::F32 => build::<f32>(&device, &stream_config, sink),
        SampleFormat::F64 => build::<f64>(&device, &stream_config, sink),
        other => return Err(format!("Unsupported microphone sample format {other:?}")),
    }?;
    stream
        .play()
        .map_err(|e| format!("Couldn't start the microphone: {e}"))?;
    Ok(OpenedStream {
        _stream: stream,
        sample_rate,
        device_id: active_device_id,
        health,
    })
}

/// Everything the device callback owns.
struct Sink {
    channels: usize,
    buffer: Buffer,
    level: Arc<AtomicU32>,
    health: Arc<StreamHealth>,
    meter: LevelMeter,
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut sink: Sink,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let err_health = sink.health.clone();
    device
        .build_input_stream(
            *config,
            move |data: &[T], _: &_| {
                sink.health.record_callback();
                // Only the capture thread also locks, and only after the stream
                // is dropped, so this never waits. Recovering from poisoning keeps
                // a panic elsewhere from panicking the audio thread too.
                let mut buf = sink.buffer.lock_unpoisoned();
                let start = buf.len();
                // Downmix to mono by averaging each frame's channels.
                buf.extend(data.chunks(sink.channels).map(|frame| {
                    frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / frame.len() as f32
                }));
                if let Some(level) = sink.meter.push(&buf[start..]) {
                    sink.level.store(level.to_bits(), Ordering::Relaxed);
                }
            },
            move |err| {
                eprintln!("[audio] stream error: {err}");
                err_health.had_error.store(true, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| format!("Couldn't open the microphone: {e}"))
}

/// Turns incoming audio into a steady 0..1 loudness for the pill's waveform,
/// the same way the macOS app does: loudness in decibels rather than raw
/// amplitude, a gate so room noise stays flat, and smoothing that rises fast
/// and falls slowly.
struct LevelMeter {
    sum_squares: f64,
    count: usize,
    peak: f32,
    smoothed: f32,
    last_sent: Instant,
}

impl LevelMeter {
    /// Quietest level shown, in dBFS. Everything below reads as silence.
    const FLOOR_DB: f32 = -58.0;
    /// Share of the scale treated as background noise and cut off.
    const NOISE_GATE: f32 = 0.25;
    const RISE: f32 = 0.55;
    const FALL: f32 = 0.18;

    fn new() -> Self {
        Self {
            sum_squares: 0.0,
            count: 0,
            peak: 0.0,
            smoothed: 0.0,
            last_sent: Instant::now(),
        }
    }

    /// Adds samples, and returns a new smoothed level once per `LEVEL_INTERVAL`.
    fn push(&mut self, samples: &[f32]) -> Option<f32> {
        for s in samples {
            self.sum_squares += f64::from(*s) * f64::from(*s);
            self.peak = self.peak.max(s.abs());
        }
        self.count += samples.len();
        if self.last_sent.elapsed() < LEVEL_INTERVAL || self.count == 0 {
            return None;
        }

        let rms = (self.sum_squares / self.count as f64).sqrt() as f32;
        let level = level_from_amplitudes(rms, self.peak);
        let rate = if level > self.smoothed {
            Self::RISE
        } else {
            Self::FALL
        };
        self.smoothed += (level - self.smoothed) * rate;

        self.sum_squares = 0.0;
        self.count = 0;
        self.peak = 0.0;
        self.last_sent = Instant::now();
        Some(self.smoothed)
    }
}

/// Maps RMS and peak amplitude (0..1) to a gated 0..1 display level.
fn level_from_amplitudes(rms: f32, peak: f32) -> f32 {
    let normalize = |amplitude: f32| {
        let db = 20.0 * amplitude.max(1e-5).log10();
        ((db - LevelMeter::FLOOR_DB) / -LevelMeter::FLOOR_DB).clamp(0.0, 1.0)
    };
    let level = (normalize(rms) * 0.8).max(normalize(peak));
    ((level - LevelMeter::NOISE_GATE) / (1.0 - LevelMeter::NOISE_GATE)).clamp(0.0, 1.0)
}

/// Converts mono audio between sample rates using windowed-sinc interpolation.
/// When downsampling, the filter cutoff drops to the new Nyquist frequency so
/// high frequencies don't fold back into the speech band.
///
/// A rate of zero has no meaningful conversion and yields no samples.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == 0 || to == 0 {
        return Vec::new();
    }
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    const ZERO_CROSSINGS: f64 = 12.0;
    let ratio = f64::from(to) / f64::from(from);
    let cutoff = ratio.min(1.0) * 0.95;
    let radius = ZERO_CROSSINGS / cutoff;
    let out_len = (input.len() as f64 * ratio).round() as usize;
    let last = input.len() - 1;

    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let center = i as f64 / ratio;
        // Float-to-int casts saturate, so a negative start clamps to 0.
        let lo = (center - radius).ceil().max(0.0) as usize;
        let hi = ((center + radius).floor() as usize).min(last);
        let mut sum = 0.0;
        let mut weight = 0.0;
        for (j, sample) in input.iter().enumerate().take(hi + 1).skip(lo) {
            let x = j as f64 - center;
            let t = std::f64::consts::PI * x * cutoff;
            let sinc = if t.abs() < 1e-9 { 1.0 } else { t.sin() / t };
            // Hann window over the filter's width.
            let window = 0.5 + 0.5 * (std::f64::consts::PI * x / radius).cos();
            let w = sinc * window;
            sum += f64::from(*sample) * w;
            weight += w;
        }
        out.push(if weight.abs() > 1e-9 {
            (sum / weight) as f32
        } else {
            0.0
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: u32, secs: f64) -> Vec<f32> {
        let n = (rate as f64 * secs) as usize;
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32)
            .collect()
    }

    fn rms(samples: &[f32]) -> f64 {
        let body = &samples[samples.len() / 10..samples.len() * 9 / 10];
        (body.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / body.len() as f64).sqrt()
    }

    #[test]
    fn level_is_flat_for_silence_and_noise_and_high_for_speech() {
        assert_eq!(level_from_amplitudes(0.0, 0.0), 0.0);
        // Room noise around -50 dBFS stays below the gate.
        assert_eq!(level_from_amplitudes(0.002, 0.004), 0.0);
        // Normal speech around -20 dBFS peaks shows clearly.
        let speech = level_from_amplitudes(0.03, 0.1);
        assert!(speech > 0.4 && speech < 0.8, "speech level {speech}");
        assert_eq!(level_from_amplitudes(1.0, 1.0), 1.0);
    }

    #[test]
    fn level_ignores_nan_samples() {
        let level = level_from_amplitudes(f32::NAN, f32::NAN);
        assert_eq!(level, 0.0);
    }

    #[test]
    fn meter_waits_for_its_interval_and_stays_in_range() {
        let mut meter = LevelMeter::new();
        assert_eq!(meter.push(&[1.0; 480]), None);
        meter.last_sent -= LEVEL_INTERVAL;
        let level = meter.push(&[1.0; 480]).expect("interval elapsed");
        assert!((0.0..=1.0).contains(&level), "level {level}");
        // A loud burst rises toward full scale but is smoothed.
        assert!(level < 1.0);
        // Nothing new to measure.
        meter.last_sent -= LEVEL_INTERVAL;
        assert_eq!(meter.push(&[]), None);
    }

    #[test]
    fn output_length_follows_the_rate_ratio() {
        assert_eq!(resample(&vec![0.0; 48_000], 48_000, 16_000).len(), 16_000);
        assert_eq!(resample(&vec![0.0; 44_100], 44_100, 16_000).len(), 16_000);
        assert_eq!(resample(&vec![0.0; 8_000], 8_000, 16_000).len(), 16_000);
    }

    #[test]
    fn same_rate_is_a_copy() {
        let input = vec![0.1, -0.2, 0.3];
        assert_eq!(resample(&input, 16_000, 16_000), input);
    }

    #[test]
    fn tiny_and_degenerate_inputs_do_not_panic() {
        assert!(resample(&[], 48_000, 16_000).is_empty());
        assert!(resample(&[0.5], 0, 16_000).is_empty());
        assert!(resample(&[0.5], 48_000, 0).is_empty());
        // One sample at 48 kHz rounds to no output at 16 kHz.
        assert!(resample(&[0.5], 48_000, 16_000).is_empty());
        // A constant signal stays constant when upsampled, even from one sample.
        let up = resample(&[0.5], 8_000, 16_000);
        assert_eq!(up.len(), 2);
        assert!(up.iter().all(|s| (s - 0.5).abs() < 1e-6), "{up:?}");
        let up = resample(&[0.25, 0.25], 16_000, 48_000);
        assert_eq!(up.len(), 6);
        assert!(up.iter().all(|s| (s - 0.25).abs() < 1e-6), "{up:?}");
    }

    #[test]
    fn speech_band_tones_keep_their_level() {
        for rate in [44_100, 48_000] {
            let out = resample(&sine(440.0, rate, 1.0), rate, 16_000);
            let expected = std::f64::consts::FRAC_1_SQRT_2;
            assert!(
                (rms(&out) - expected).abs() < 0.02,
                "rate {rate}: {}",
                rms(&out)
            );
        }
    }

    #[test]
    fn tones_above_the_new_nyquist_are_removed() {
        let out = resample(&sine(12_000.0, 48_000, 1.0), 48_000, 16_000);
        assert!(rms(&out) < 0.05, "aliasing left rms {}", rms(&out));
    }

    #[test]
    fn recovery_triggers_on_error_stall_and_default_device_change() {
        let active = Duration::from_millis(100);
        assert_eq!(
            recovery_reason(false, active, true, Some("mic-a"), Some("mic-a")),
            None
        );
        assert_eq!(
            recovery_reason(false, active, true, Some("mic-a"), None),
            None
        );
        assert_eq!(
            recovery_reason(true, active, false, Some("mic-a"), Some("mic-a")),
            Some("stream error")
        );
        assert_eq!(
            recovery_reason(false, STREAM_STALL_TIMEOUT, false, Some("mic-a"), None),
            Some("stream stalled")
        );
        assert_eq!(
            recovery_reason(false, active, true, Some("mic-a"), Some("mic-b")),
            Some("default input changed")
        );
        // Explicit device selection ignores unrelated changes to the OS default.
        assert_eq!(
            recovery_reason(false, active, false, Some("mic-a"), Some("mic-b")),
            None
        );
    }

    #[test]
    fn segments_from_different_rates_append_at_whisper_rate() {
        let mut combined = Vec::new();
        let mut first = sine(440.0, 48_000, 0.5);
        append_resampled_segment(&mut combined, &mut first, 48_000);
        assert!(first.is_empty());

        let mut second = sine(440.0, 16_000, 0.5);
        append_resampled_segment(&mut combined, &mut second, 16_000);
        assert!(second.is_empty());

        assert_eq!(combined.len(), 16_000);
    }
}
