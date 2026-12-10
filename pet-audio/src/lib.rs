//! Small alert chime used by the desktop, daemon and Android frontends.
//!
//! The waveform is synthesised in Rust and rendered as mono 16-bit PCM.  On
//! Linux it is played through the `alsa` crate; Android uses the NDK AAudio
//! API.  Playback happens on a background thread so an alert never stalls the
//! UI or HTTP thread, and no external player program is spawned.

use pet_core::Severity;
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// Sample rate used by the generated chime and the native output streams.
pub const SAMPLE_RATE: u32 = 48_000;
/// Default playback volume, as a fraction of full scale.
pub const DEFAULT_VOLUME: f32 = 0.55;
/// Do not start another chime while a previous one is still starting.  This
/// keeps a burst of alerts from producing a pile of overlapping sounds.
const MIN_RING_INTERVAL: Duration = Duration::from_millis(160);
const ATTACK_SECONDS: f64 = 0.006;
const RELEASE_SECONDS: f64 = 0.035;
const NOTE_AMPLITUDE: f64 = 0.35;

/// Runtime configuration for alert sounds.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundConfig {
    /// Whether new alerts play a chime.
    pub enabled: bool,
    /// Playback volume in `0.0..=1.0`.
    pub volume: f32,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            volume: DEFAULT_VOLUME,
        }
    }
}

impl SoundConfig {
    /// Read `PET_SOUND` and `PET_SOUND_VOLUME`.
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Ok(value) = env::var("PET_SOUND") {
            config.enabled = parse_bool(&value, true);
        }
        if let Ok(value) = env::var("PET_SOUND_VOLUME") {
            if let Ok(volume) = value.trim().parse::<f32>() {
                config.volume = volume.clamp(0.0, 1.0);
            }
        }
        config
    }

    /// A configuration that never produces audio.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
}

fn parse_bool(value: &str, default: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

/// Plays an alert chime when asked.  Cheap to clone through an `Arc` and safe
/// to call from the HTTP request thread.
#[derive(Debug)]
pub struct Notifier {
    config: SoundConfig,
    last_ring: Mutex<Option<Instant>>,
}

impl Notifier {
    pub fn from_env() -> Self {
        Self::new(SoundConfig::from_env())
    }

    pub fn new(config: SoundConfig) -> Self {
        Self {
            config,
            last_ring: Mutex::new(None),
        }
    }

    pub fn config(&self) -> &SoundConfig {
        &self.config
    }

    /// Play a chime for the given severity without blocking the caller.
    pub fn ring(&self, severity: Severity) {
        if !self.config.enabled || self.config.volume <= 0.0 {
            return;
        }
        let now = Instant::now();
        {
            let mut last = self
                .last_ring
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if last.is_some_and(|previous| now.duration_since(previous) < MIN_RING_INTERVAL) {
                return;
            }
            *last = Some(now);
        }

        let samples = synthesize(severity, self.config.volume);
        let spawn = thread::Builder::new()
            .name("pet-alert-ring".into())
            .spawn(move || {
                if let Err(error) = play(&samples) {
                    report_error_once(&error);
                }
            });
        if let Err(error) = spawn {
            report_error_once(&format!("could not start ring thread: {error}"));
        }
    }
}

fn report_error_once(message: &str) {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::Relaxed) {
        eprintln!("pet-audio: {message}");
    }
}

#[derive(Debug, Clone, Copy)]
struct Note {
    start: f64,
    duration: f64,
    frequency: f64,
}

const INFO_NOTES: &[Note] = &[
    Note {
        start: 0.00,
        duration: 0.14,
        frequency: 880.00,
    },
    Note {
        start: 0.12,
        duration: 0.24,
        frequency: 1_174.66,
    },
];

const SUCCESS_NOTES: &[Note] = &[
    Note {
        start: 0.00,
        duration: 0.12,
        frequency: 1_046.50,
    },
    Note {
        start: 0.10,
        duration: 0.12,
        frequency: 1_318.51,
    },
    Note {
        start: 0.20,
        duration: 0.28,
        frequency: 1_567.98,
    },
];

const WARNING_NOTES: &[Note] = &[
    Note {
        start: 0.00,
        duration: 0.16,
        frequency: 659.25,
    },
    Note {
        start: 0.22,
        duration: 0.22,
        frequency: 659.25,
    },
];

const ERROR_NOTES: &[Note] = &[
    Note {
        start: 0.00,
        duration: 0.16,
        frequency: 440.00,
    },
    Note {
        start: 0.17,
        duration: 0.16,
        frequency: 349.23,
    },
    Note {
        start: 0.34,
        duration: 0.32,
        frequency: 293.66,
    },
];

fn notes_for(severity: Severity) -> &'static [Note] {
    match severity {
        Severity::Info => INFO_NOTES,
        Severity::Success => SUCCESS_NOTES,
        Severity::Warning => WARNING_NOTES,
        Severity::Error => ERROR_NOTES,
    }
}

/// Render the severity-specific chime as mono 16-bit PCM samples.
pub fn synthesize(severity: Severity, volume: f32) -> Vec<i16> {
    let notes = notes_for(severity);
    let duration = notes
        .iter()
        .map(|note| note.start + note.duration)
        .fold(0.0, f64::max)
        + 0.035;
    let total = (duration * f64::from(SAMPLE_RATE)).ceil() as usize;
    let mut mixed = vec![0.0_f64; total];
    for note in notes {
        let first = (note.start * f64::from(SAMPLE_RATE)) as usize;
        let count = (note.duration * f64::from(SAMPLE_RATE)) as usize;
        for offset in 0..count {
            let index = first + offset;
            if index >= mixed.len() {
                break;
            }
            let time = offset as f64 / f64::from(SAMPLE_RATE);
            let phase = std::f64::consts::TAU * note.frequency * time;
            let envelope = envelope(time, note.duration);
            mixed[index] += (phase.sin() + 0.22 * (2.0 * phase).sin()) * envelope;
        }
    }

    let amplitude = f64::from(volume.clamp(0.0, 1.0)) * NOTE_AMPLITUDE;
    mixed
        .into_iter()
        .map(|sample| ((sample * amplitude).clamp(-1.0, 1.0) * f64::from(i16::MAX)).round() as i16)
        .collect()
}

fn envelope(time: f64, duration: f64) -> f64 {
    let attack = (time / ATTACK_SECONDS).clamp(0.0, 1.0);
    let release_start = (duration - RELEASE_SECONDS).max(0.0);
    let release = if time > release_start {
        ((duration - time) / RELEASE_SECONDS).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let decay = (-2.5 * time / duration.max(f64::EPSILON)).exp();
    attack * release * decay
}

#[cfg(target_os = "linux")]
fn play(samples: &[i16]) -> Result<(), String> {
    linux::play(samples)
}

#[cfg(target_os = "linux")]
mod linux {
    //! Native Linux playback through the `alsa` crate.

    use super::SAMPLE_RATE;
    use alsa::pcm::{Access, Format, HwParams, State, PCM};
    use alsa::{Direction, ValueOr};

    pub(super) fn play(samples: &[i16]) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }

        let mut errors = Vec::new();
        for device in ["default", "pulse", "pipewire", "sysdefault"] {
            match play_on_device(device, samples) {
                Ok(()) => return Ok(()),
                Err(error) => errors.push(format!("{device}: {error}")),
            }
        }
        Err(format!(
            "could not play alert sound through ALSA ({})",
            errors.join("; ")
        ))
    }

    fn play_on_device(device: &str, samples: &[i16]) -> Result<(), String> {
        let pcm = PCM::new(device, Direction::Playback, false)
            .map_err(|error| format!("open: {error}"))?;
        {
            let params =
                HwParams::any(&pcm).map_err(|error| format!("hardware parameters: {error}"))?;
            params
                .set_channels(1)
                .map_err(|error| format!("channels: {error}"))?;
            params
                .set_rate(SAMPLE_RATE, ValueOr::Nearest)
                .map_err(|error| format!("sample rate: {error}"))?;
            params
                .set_format(Format::s16())
                .map_err(|error| format!("format: {error}"))?;
            params
                .set_access(Access::RWInterleaved)
                .map_err(|error| format!("access: {error}"))?;
            pcm.hw_params(&params)
                .map_err(|error| format!("apply hardware parameters: {error}"))?;
        }

        let stream = pcm
            .io_i16()
            .map_err(|error| format!("open stream: {error}"))?;
        let mut written = 0;
        while written < samples.len() {
            match stream.writei(&samples[written..]) {
                Ok(0) => return Err("ALSA accepted zero frames".into()),
                Ok(count) => written += count,
                Err(error) => {
                    pcm.try_recover(error, true)
                        .map_err(|error| format!("write: {error}"))?;
                }
            }
        }

        if pcm.state() != State::Running {
            pcm.start().map_err(|error| format!("start: {error}"))?;
        }
        pcm.drain().map_err(|error| format!("drain: {error}"))
    }
}

#[cfg(target_os = "android")]
fn play(samples: &[i16]) -> Result<(), String> {
    use ndk::audio::{
        AudioDirection, AudioFormat, AudioPerformanceMode, AudioSharingMode, AudioStreamBuilder,
        AudioStreamState,
    };

    if samples.is_empty() {
        return Ok(());
    }
    let stream = AudioStreamBuilder::new()
        .map_err(|error| format!("could not create AAudio builder: {error}"))?
        .direction(AudioDirection::Output)
        .format(AudioFormat::PCM_I16)
        .sample_rate(SAMPLE_RATE as i32)
        .channel_count(1)
        .performance_mode(AudioPerformanceMode::LowLatency)
        .sharing_mode(AudioSharingMode::Shared)
        .open_stream()
        .map_err(|error| format!("could not open AAudio output: {error}"))?;
    stream
        .request_start()
        .map_err(|error| format!("could not start AAudio output: {error}"))?;

    let mut written = 0;
    while written < samples.len() {
        let remaining = (samples.len() - written) as i32;
        let pointer = samples[written..].as_ptr().cast();
        // SAFETY: `pointer` references the remaining samples and `remaining`
        // is exactly the number of frames available in that slice.
        let count = unsafe { stream.write(pointer, remaining, 1_000_000_000) }
            .map_err(|error| format!("could not write AAudio samples: {error}"))?;
        if count == 0 {
            break;
        }
        written += count as usize;
    }

    stream
        .request_stop()
        .map_err(|error| format!("could not stop AAudio output: {error}"))?;
    let _ = stream.wait_for_state_change(AudioStreamState::Stopping, 2_000_000_000);
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn play(_samples: &[i16]) -> Result<(), String> {
    Err("alert sounds are supported on Linux and Android".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_severity_produces_audible_pcm() {
        for severity in [
            Severity::Info,
            Severity::Success,
            Severity::Warning,
            Severity::Error,
        ] {
            let samples = synthesize(severity, 1.0);
            assert!(samples.len() > SAMPLE_RATE as usize / 4);
            assert!(samples.iter().any(|sample| *sample != 0));
            assert_eq!(samples, synthesize(severity, 1.0));
        }
    }

    #[test]
    fn volume_scales_the_waveform_and_zero_is_silent() {
        let loud = synthesize(Severity::Warning, 1.0);
        let quiet = synthesize(Severity::Warning, 0.1);
        let silent = synthesize(Severity::Warning, 0.0);
        let peak = |samples: &[i16]| samples.iter().map(|sample| sample.unsigned_abs()).max();
        assert!(peak(&loud) > peak(&quiet));
        assert_eq!(peak(&silent), Some(0));
    }

    #[test]
    fn config_parsing_handles_common_boolean_spellings() {
        assert!(parse_bool("yes", false));
        assert!(parse_bool("ON", false));
        assert!(!parse_bool("0", true));
        assert!(!parse_bool("off", true));
        assert!(parse_bool("unexpected", true));
        assert_eq!(
            SoundConfig::disabled(),
            SoundConfig {
                enabled: false,
                ..SoundConfig::default()
            }
        );
    }

    #[test]
    fn disabled_notifier_never_spawns_audio_work() {
        let notifier = Notifier::new(SoundConfig::disabled());
        assert!(!notifier.config().enabled);
        notifier.ring(Severity::Error);
        assert!(notifier.last_ring.lock().unwrap().is_none());
    }
}
