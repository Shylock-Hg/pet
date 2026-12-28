//! Small alert ringtone used by the desktop, daemon and Android frontends.
//!
//! The waveform is synthesised in Rust and rendered as mono 16-bit PCM.  On
//! Linux it is played through the `alsa` crate; Android uses the NDK AAudio
//! API.  A chime repeats for up to 30 seconds while its alert is unconfirmed,
//! and stops as soon as the alert is dismissed.  Playback happens on a
//! background thread so an alert never stalls the UI or HTTP thread, and no
//! external player program is spawned.

use pet_core::{unix_millis, Alert, Severity};
use std::collections::HashMap;
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Sample rate used by the generated chime and the native output streams.
pub const SAMPLE_RATE: u32 = 48_000;
/// Default playback volume, as a fraction of full scale.
pub const DEFAULT_VOLUME: f32 = 0.9;
/// How long an unconfirmed alert keeps ringing.  Dismissing the alert stops it
/// early; if nobody confirms it, the ringtone stops automatically after this
/// much time.
pub const RING_DURATION: Duration = Duration::from_secs(30);
/// Pause between repeats of the chime while an alert is unconfirmed.
pub const RING_REPEAT_INTERVAL: Duration = Duration::from_millis(1_200);
/// Do not start another chime while a previous one is still starting.  This
/// keeps a burst of alerts from producing a pile of overlapping sounds.
const MIN_RING_INTERVAL: Duration = Duration::from_millis(160);
/// Target interval for checking cancellation during Linux playback and between rings.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);
const ATTACK_SECONDS: f64 = 0.006;
const RELEASE_SECONDS: f64 = 0.035;
const NOTE_AMPLITUDE: f64 = 0.55;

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

/// Plays an alert ringtone when asked.  Cheap to share through an `Arc` and
/// safe to call from the HTTP request thread.
#[derive(Debug)]
pub struct Notifier {
    config: SoundConfig,
    state: Arc<Mutex<RingState>>,
    next_token: AtomicU64,
}

#[derive(Debug, Clone)]
struct RingSession {
    token: u64,
    stop: Arc<AtomicBool>,
    deadline: Instant,
    expires_at_ms: Option<u64>,
}

impl RingSession {
    fn new(token: u64, start: Instant, expires_at_ms: Option<u64>) -> Self {
        Self {
            token,
            stop: Arc::new(AtomicBool::new(false)),
            deadline: start + RING_DURATION,
            expires_at_ms,
        }
    }

    fn stopped(&self) -> bool {
        self.stopped_at(Instant::now(), unix_millis())
    }

    fn stopped_at(&self, now: Instant, wall_ms: u64) -> bool {
        // Linux Instant pauses during suspend. The bubble's Unix expiry
        // still advances, even if the desktop cannot draw a frame on wake.
        self.stop.load(Ordering::SeqCst)
            || now >= self.deadline
            || self.expires_at_ms.is_some_and(|end| wall_ms >= end)
    }
}

#[derive(Debug, Default)]
struct RingState {
    last_ring: Option<Instant>,
    active: HashMap<String, RingSession>,
}

impl Notifier {
    pub fn from_env() -> Self {
        Self::new(SoundConfig::from_env())
    }

    pub fn new(config: SoundConfig) -> Self {
        Self {
            config,
            state: Arc::new(Mutex::new(RingState::default())),
            next_token: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> &SoundConfig {
        &self.config
    }

    /// Start an unconfirmed ringtone for the given severity.  Use
    /// [`Notifier::confirm_all`] to stop it, or [`Notifier::ring_alert`] when
    /// the alert id is available so a single alert can be confirmed.
    pub fn ring(&self, severity: Severity) {
        self.start_ring(String::new(), severity, None);
    }

    /// Start a ringtone that repeats for up to [`RING_DURATION`] until the
    /// alert is confirmed with [`Notifier::confirm`].
    pub fn ring_alert(&self, alert: &Alert) {
        self.start_ring(alert.id.clone(), alert.severity, None);
    }

    /// Advance the paused queue without silencing unrelated live alerts.
    /// A resumed chime bypasses burst throttling and stops at bubble expiry.
    pub fn resume_alert(&self, previous: Option<&str>, current: Option<&Alert>) {
        if let Some(id) = previous {
            self.confirm(id);
        }
        if let Some(alert) = current {
            self.start_ring(alert.id.clone(), alert.severity, Some(alert.expires_at_ms));
        }
    }

    /// Stop the ringtone for one alert.  This is safe to call for alerts that
    /// are not ringing or have already timed out.
    pub fn confirm(&self, alert_id: &str) {
        let mut state = self.lock_state();
        if let Some(session) = state.active.remove(alert_id) {
            session.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Stop every active ringtone, for example after clearing all alerts.
    pub fn confirm_all(&self) {
        let mut state = self.lock_state();
        // A quick pause/resume should not throttle the first resumed alert.
        state.last_ring = None;
        for (_, session) in state.active.drain() {
            session.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Whether an alert currently has an active ringtone.
    pub fn is_ringing(&self, alert_id: &str) -> bool {
        let state = self.lock_state();
        state
            .active
            .get(alert_id)
            .is_some_and(|session| !session.stopped())
    }

    /// Number of alerts whose ringtone is still active.
    pub fn active_ring_count(&self) -> usize {
        let state = self.lock_state();
        state
            .active
            .values()
            .filter(|session| !session.stopped())
            .count()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RingState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn start_ring(&self, key: String, severity: Severity, resumed_until_ms: Option<u64>) {
        if !self.config.enabled || self.config.volume <= 0.0 {
            return;
        }

        let mut state = self.lock_state();
        let now = Instant::now();
        if resumed_until_ms.is_none()
            && state
                .last_ring
                .is_some_and(|previous| now.duration_since(previous) < MIN_RING_INTERVAL)
        {
            return;
        }
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let session = RingSession::new(token, now, resumed_until_ms);
        if session.stopped() {
            return;
        }
        if let Some(previous) = state.active.insert(key.clone(), session.clone()) {
            previous.stop.store(true, Ordering::SeqCst);
        }
        state.last_ring = Some(now);
        drop(state);

        let volume = self.config.volume;
        let state = Arc::clone(&self.state);
        let thread_key = key.clone();
        let spawn = thread::Builder::new()
            .name("pet-alert-ring".into())
            .spawn(move || {
                let samples = synthesize(severity, volume);
                play_ring(&samples, &session);
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state
                    .active
                    .get(&thread_key)
                    .is_some_and(|session| session.token == token)
                {
                    state.active.remove(&thread_key);
                }
            });
        if let Err(error) = spawn {
            let mut state = self.lock_state();
            if state
                .active
                .get(&key)
                .is_some_and(|session| session.token == token)
            {
                state.active.remove(&key);
            }
            report_error_once(&format!("could not start ring thread: {error}"));
        }
    }
}

fn play_ring(samples: &[i16], session: &RingSession) {
    while !session.stopped() {
        if let Err(error) = play(samples, session) {
            report_error_once(&error);
            return;
        }
        let next = (Instant::now() + RING_REPEAT_INTERVAL).min(session.deadline);
        while !session.stopped() {
            let wait = next.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                break;
            }
            thread::sleep(wait.min(CANCEL_POLL_INTERVAL));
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
use linux::play;

#[cfg(target_os = "linux")]
mod linux {
    //! Native Linux playback through the `alsa` crate.

    use super::{RingSession, CANCEL_POLL_INTERVAL, SAMPLE_RATE};
    use alsa::pcm::{Access, Format, HwParams, State, PCM};
    use alsa::{Direction, ValueOr};

    const WRITE_FRAMES: usize =
        SAMPLE_RATE as usize * CANCEL_POLL_INTERVAL.as_millis() as usize / 1_000;

    pub(super) fn play(samples: &[i16], session: &RingSession) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }

        let mut errors = Vec::new();
        for device in ["default", "pulse", "pipewire", "sysdefault"] {
            if session.stopped() {
                return Ok(());
            }
            match play_on_device(device, samples, session) {
                Ok(()) => return Ok(()),
                Err(error) => errors.push(format!("{device}: {error}")),
            }
        }
        Err(format!(
            "could not play alert sound through ALSA ({})",
            errors.join("; ")
        ))
    }

    fn play_on_device(device: &str, samples: &[i16], session: &RingSession) -> Result<(), String> {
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
            // Avoid queuing the entire chime in a blocking write or drain.
            params
                .set_buffer_size_near(WRITE_FRAMES as _)
                .map_err(|error| format!("buffer size: {error}"))?;
            pcm.hw_params(&params)
                .map_err(|error| format!("apply hardware parameters: {error}"))?;
        }

        let stream = pcm
            .io_i16()
            .map_err(|error| format!("open stream: {error}"))?;
        let mut written = 0;
        loop {
            // Pausing can race with device setup as well as playback. Discard
            // buffered sound and never retry a cancelled chime on another device.
            if session.stopped() {
                let _ = pcm.drop();
                return Ok(());
            }
            if written == samples.len() {
                break;
            }
            let end = (written + WRITE_FRAMES).min(samples.len());
            match stream.writei(&samples[written..end]) {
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
fn play(samples: &[i16], _session: &RingSession) -> Result<(), String> {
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
fn play(_samples: &[i16], _session: &RingSession) -> Result<(), String> {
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
    fn ring_duration_matches_the_30_second_requirement() {
        assert_eq!(RING_DURATION, Duration::from_secs(30));
        assert!(RING_REPEAT_INTERVAL < RING_DURATION);
        assert!(SoundConfig::default().volume > 0.55);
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
    fn stopping_all_rings_resets_burst_throttling() {
        let notifier = Notifier::new(SoundConfig::default());
        let session = RingSession::new(0, Instant::now(), None);
        let stop = Arc::clone(&session.stop);
        {
            let mut state = notifier.lock_state();
            state.last_ring = Some(Instant::now());
            state.active.insert("old".into(), session);
        }
        notifier.confirm_all();
        assert!(stop.load(Ordering::SeqCst));
        assert_eq!(notifier.active_ring_count(), 0);
        assert!(notifier.lock_state().last_ring.is_none());
    }

    #[test]
    fn suspend_expires_resumed_playback_while_the_monotonic_clock_is_frozen() {
        let start = Instant::now();
        let resumed = RingSession::new(1, start, Some(10_000));
        let live = RingSession::new(2, start, None);
        assert!(!resumed.stopped_at(start, 0));
        assert!(resumed.stopped_at(start, 60_000));
        assert!(!live.stopped_at(start, 60_000));
        assert!(resumed.stopped_at(start + RING_DURATION, 0));
        assert!(live.stopped_at(start + RING_DURATION, 0));
    }

    #[test]
    fn delayed_resume_notification_cannot_ring_an_expired_bubble() {
        let notifier = Notifier::new(SoundConfig::default());
        let expired = pet_core::AlertRequest::info("expired", "")
            .into_alert(0)
            .unwrap();
        notifier.resume_alert(None, Some(&expired));
        assert!(notifier.lock_state().last_ring.is_none());
        assert_eq!(notifier.active_ring_count(), 0);
    }

    #[test]
    fn disabled_notifier_never_spawns_audio_work() {
        let notifier = Notifier::new(SoundConfig::disabled());
        assert!(!notifier.config().enabled);
        notifier.ring(Severity::Error);
        assert!(notifier.lock_state().last_ring.is_none());
        assert_eq!(notifier.active_ring_count(), 0);
        notifier.confirm("missing");
        notifier.confirm_all();
    }
}
