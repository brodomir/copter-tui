use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rodio::{OutputStream, OutputStreamHandle, Sink, Source};

const SAMPLE_RATE: u32 = 44_100;

pub struct AudioEngine {
    _stream: Option<OutputStream>,
    handle: Option<OutputStreamHandle>,
    _rotor_sink: Option<Sink>,
    playing: Arc<AtomicBool>,
    thrusting: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
}

impl AudioEngine {
    pub fn new() -> Self {
        let playing = Arc::new(AtomicBool::new(false));
        let thrusting = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));

        let Ok((stream, handle)) = OutputStream::try_default() else {
            return Self {
                _stream: None,
                handle: None,
                _rotor_sink: None,
                playing,
                thrusting,
                muted,
            };
        };

        let rotor_sink = Sink::try_new(&handle).ok();
        if let Some(sink) = &rotor_sink {
            sink.append(RotorSource::new(
                Arc::clone(&playing),
                Arc::clone(&thrusting),
                Arc::clone(&muted),
            ));
            sink.play();
        }

        Self {
            _stream: Some(stream),
            handle: Some(handle),
            _rotor_sink: rotor_sink,
            playing,
            thrusting,
            muted,
        }
    }

    pub fn set_state(&self, playing: bool, thrusting: bool) {
        self.playing.store(playing, Ordering::Relaxed);
        self.thrusting.store(thrusting, Ordering::Relaxed);
    }

    pub fn toggle_mute(&self) -> bool {
        let next = !self.muted.load(Ordering::Relaxed);
        self.muted.store(next, Ordering::Relaxed);
        next
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn is_available(&self) -> bool {
        self.handle.is_some()
    }

    pub fn play_crash(&self) {
        if self.muted.load(Ordering::Relaxed) {
            return;
        }
        if let Some(handle) = &self.handle {
            if let Ok(sink) = Sink::try_new(handle) {
                sink.append(CrashSource::new());
                sink.detach();
            }
        }
    }
}

struct RotorSource {
    playing: Arc<AtomicBool>,
    thrusting: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    tone_phase: f32,
    chop_phase: f32,
    env: f32,
    smooth_thrust: f32,
}

impl RotorSource {
    fn new(
        playing: Arc<AtomicBool>,
        thrusting: Arc<AtomicBool>,
        muted: Arc<AtomicBool>,
    ) -> Self {
        Self {
            playing,
            thrusting,
            muted,
            tone_phase: 0.0,
            chop_phase: 0.0,
            env: 0.0,
            smooth_thrust: 0.0,
        }
    }
}

impl Iterator for RotorSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let active =
            self.playing.load(Ordering::Relaxed) && !self.muted.load(Ordering::Relaxed);
        let target_env = if active { 1.0 } else { 0.0 };
        self.env += (target_env - self.env) * 0.0025;

        let target_thrust = if self.thrusting.load(Ordering::Relaxed) {
            1.0
        } else {
            0.0
        };
        self.smooth_thrust += (target_thrust - self.smooth_thrust) * 0.0015;

        if self.env < 0.0005 {
            return Some(0.0);
        }

        let sr = SAMPLE_RATE as f32;
        let chop_freq = 15.0 + 7.5 * self.smooth_thrust;
        let tone_freq = 60.0 + 28.0 * self.smooth_thrust;

        self.chop_phase = (self.chop_phase + chop_freq / sr).fract();
        self.tone_phase = (self.tone_phase + tone_freq / sr).fract();

        // Rhythmic blade-slap pulse + low engine fundamental
        let pulse = (1.0 - self.chop_phase).powf(2.2);
        let wave = (self.tone_phase * TAU).sin() * 0.7
            + (self.tone_phase * TAU * 2.0).sin() * 0.3;

        let gain = 0.06 + 0.10 * self.smooth_thrust;
        Some(wave * pulse * gain * self.env)
    }
}

impl Source for RotorSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        1
    }

    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

struct CrashSource {
    sample_idx: usize,
    total_samples: usize,
    phase: f32,
    rng: u64,
}

impl CrashSource {
    fn new() -> Self {
        Self {
            sample_idx: 0,
            total_samples: (SAMPLE_RATE as f32 * 0.38) as usize,
            phase: 0.0,
            rng: 0x1234_5678_9abc_def1,
        }
    }

    fn next_noise(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        ((x >> 40) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0
    }
}

impl Iterator for CrashSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.sample_idx >= self.total_samples {
            return None;
        }
        let t = self.sample_idx as f32 / self.total_samples as f32;
        self.sample_idx += 1;

        let env = (1.0 - t).powf(1.8);
        let boom_freq = 120.0 * (1.0 - t * 0.72);
        self.phase = (self.phase + boom_freq / SAMPLE_RATE as f32).fract();

        let thud = (self.phase * TAU).sin() * 0.55;
        let noise = self.next_noise() * 0.45;
        Some((thud + noise) * env * 0.35)
    }
}

impl Source for CrashSource {
    fn current_frame_len(&self) -> Option<usize> {
        Some(self.total_samples.saturating_sub(self.sample_idx))
    }

    fn channels(&self) -> u16 {
        1
    }

    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_millis(380))
    }
}
