use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::aec::{AecMetrics, AecProcessor, SpkSampleRing};
use crate::audio::{TARGET_SAMPLE_RATE, compute_level};
use crate::config::OutputMode;
use crate::debug_log::DebugLogger;
use crate::engine::{
    EngineCmd, HF_STATE_SPEECH_END, HF_STATE_SPEECH_START, TranscribeSource, WM_APP_HF_STATE,
};
use crate::output;

pub const CHUNK_SAMPLES: usize = 512; // 32 ms @ 16 kHz (Silero VAD frame size)
pub const PREROLL_CHUNKS: usize = 25; // ~800 ms: preserves soft-onset words like "number one" over speakers
pub const VAD_START_PROB: f32 = 0.55;
pub const VAD_CONT_PROB: f32 = 0.35;
const VAD_CONT_QUIET_PROB: f32 = 0.28;
pub const START_CONSEC_CHUNKS: usize = 2; // 64 ms debounce when speakers are silent
const START_CONSEC_SPEAKER_CHUNKS: usize = 6; // 192 ms sustained speech over active speakers
pub const MIC_RMS_GATE: f32 = 0.005;
pub const SPEAKER_GATE_RMS: f32 = 0.004;
/// Rolling speaker peak-hold window covering DAC + speaker + room reverb + mic + ADC latency.
const SPK_ENV_CHUNKS: usize = 10; // 10 * 32 ms = 320 ms
/// Minimum mic-to-speaker ratio floor required to treat audio as user speech over speakers.
pub const SPEAKER_BLEED_RATIO: f32 = 0.30;
/// Safety multiplier above the adaptively learned room bleed gain.
const BLEED_MARGIN: f32 = 1.45;
/// Maximum adaptive bleed gain (covers louder speakers without locking out normal speech).
const BLEED_GAIN_MAX: f32 = 0.55;
/// Minimum speaker envelope before adapting `bleed_gain` upward (avoids low-volume noise spikes).
const BLEED_ADAPT_MIN_SPK: f32 = 0.02;
/// Consecutive non-bleed frames required to reset silence_chunks while speakers are active.
const CONT_DEBOUNCE_SPEAKER: usize = 2;
/// Minimum mic RMS required to intentionally start a new utterance while speakers are active.
const SPEAKER_OVERRIDE_MIN_MIC: f32 = 0.035;
/// Minimum post-AEC clean RMS required to start a new utterance over active speakers.
const AEC_START_MIN_CLEAN_MIC: f32 = 0.018;
/// Minimum VAD probability required to start a new utterance over active speakers.
const AEC_START_MIN_VAD: f32 = 0.62;
/// Quiet post-resume guard preventing media unpause transients from re-triggering barge-in.
const POST_RESUME_GUARD: Duration = Duration::from_millis(350);
/// Envelope cross-correlation window (12 * 32 ms = 384 ms) and lag search (0..=192 ms).
const CORR_WINDOW: usize = 12;
const CORR_MAX_LAG: usize = 6;
const CORR_ECHO_THRESHOLD: f32 = 0.85;
pub const SILENCE_PROBE_CHUNKS: usize = 22; // ~704 ms: ask EOU head at first natural pause
pub const SILENCE_REPROBE_CHUNKS: usize = 40; // ~1.28 s: re-check EOU if first pause was unfinished
pub const SILENCE_THIRD_PROBE_CHUNKS: usize = 68; // ~2.18 s: third EOU check during long thinking pause
pub const SILENCE_FALLBACK_CHUNKS: usize = 45; // ~1.44 s: fallback when EOU head unavailable/busy
pub const SILENCE_MAX_CHUNKS: usize = 100; // ~3.20 s: patient cap when EOU says mid-sentence
pub const EOU_FINISH_THRESHOLD: f32 = 0.72;
pub const EOU_REPROBE_THRESHOLD: f32 = 0.45;
const EOU_WINDOW_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 10;
pub const TRAILING_KEEP_CHUNKS: usize = 15; // ~480 ms: preserve softening final syllables
pub const MIN_SPEECH_CHUNKS: usize = 8; // ~256 ms: keep short 2-word commands like "number one"
pub const SOFT_MAX_UTTERANCE_CHUNKS: usize = 1875; // ~60.0 s: split at next >= 256 ms word gap
const SOFT_SPLIT_SILENCE_CHUNKS: usize = 8; // ~256 ms natural inter-word breath
pub const MAX_UTTERANCE_CHUNKS: usize = 2812; // ~90.0 s: hard safety ceiling
const MAX_MANUAL_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 300; // 5 min safety cap
const MAX_PENDING_HF_JOBS: usize = 2;
const NON_INPUT_MAX_CHUNKS: usize = 156; // ~5.0 s max utterance when focused on a known non-text window
const CHATTER_AUTO_SLEEP_STRIKES: usize = 3;
const LOOPBACK_STALE_MS: u64 = 250;
const MEDIA_RESUME_GRACE_FAST: Duration = Duration::from_millis(800);
const MEDIA_RESUME_GRACE_PATIENT: Duration = Duration::from_millis(1000);
const MEDIA_REBOUND_WINDOW: Duration = Duration::from_secs(3);
const MEDIA_PAUSE_VERIFY_MS: u64 = 600;
const MONITOR_INTERVAL: Duration = Duration::from_secs(2);
const SUPPRESS_LOG_COOLDOWN: Duration = Duration::from_millis(400);
const SLOT_POOL_COUNT: usize = 64;

#[derive(Clone)]
pub struct HandsFreeRuntimeCfg {
    pub lang_mode: String,
    pub lid_langs: Vec<String>,
    pub output_mode: OutputMode,
    pub smart_format: bool,
    pub auto_pause_media: bool,
    pub flow_launcher_enabled: bool,
    pub flow_launcher_hotkey: String,
    pub flow_launcher_wake_words: Vec<String>,
    pub idle_sleep_mins: u32,
    pub strict_speaker_gate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    Silence,
    EouFinished,
    MaxDuration,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Silence => "silence",
            EndReason::EouFinished => "eou",
            EndReason::MaxDuration => "max_duration",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum SegmentEvent {
    None,
    Suppressed {
        mic_rms: f32,
        spk_rms: f32,
        vad_prob: f32,
    },
    SpeechStarted {
        mic_rms: f32,
        spk_rms: f32,
        vad_prob: f32,
        preroll_chunks: usize,
    },
    PauseProbe {
        audio_tail: Vec<f32>,
        silence_chunks: usize,
    },
    SpeechFinished {
        audio: Vec<f32>,
        reason: EndReason,
        active_chunks: usize,
        vad_peak: f32,
        reprobed: bool,
    },
    DroppedTooShort {
        active_chunks: usize,
        vad_peak: f32,
    },
}

/// Stateful fractional-phase linear resampler to 16 kHz mono.
///
/// Preserves `phase` and `prev_sample` across consecutive audio buffers so there
/// are no boundary clicks or sample-rate drift.
pub struct LinearResampler {
    src_rate: u32,
    dst_rate: u32,
    nominal_step: f64,
    step: f64,
    phase: f64,
    prev_sample: Option<f32>,
}

impl LinearResampler {
    pub fn new(src_rate: u32, dst_rate: u32) -> Self {
        let step = if dst_rate == 0 {
            1.0
        } else {
            src_rate as f64 / dst_rate as f64
        };
        Self {
            src_rate,
            dst_rate,
            nominal_step: step,
            step,
            phase: 0.0,
            prev_sample: None,
        }
    }

    #[inline]
    pub fn nominal_step(&self) -> f64 {
        self.nominal_step
    }

    #[inline]
    pub fn set_step(&mut self, step: f64) {
        if step.is_finite() && step > 0.0 {
            self.step = step;
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() || self.src_rate == 0 || self.dst_rate == 0 {
            return;
        }
        if self.src_rate == self.dst_rate && (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            self.prev_sample = input.last().copied();
            return;
        }

        // Virtual stream: index 0 is `prev_sample` (if present), followed by `input[0..]`.
        let has_prev = self.prev_sample.is_some();
        let prev = self.prev_sample.unwrap_or(input[0]);
        let offset = if has_prev { 1usize } else { 0usize };
        let total = input.len() + offset;

        let sample_at = |i: usize| -> f32 {
            if has_prev && i == 0 {
                prev
            } else {
                input[i - offset]
            }
        };

        while self.phase + 1.0 < total as f64 {
            let idx = self.phase.floor() as usize;
            let frac = (self.phase - idx as f64) as f32;
            let a = sample_at(idx);
            let b = sample_at(idx + 1);
            out.push(a + (b - a) * frac);
            self.phase += self.step;
        }

        // Shift phase relative to the next buffer whose index 0 will be `input.last()`.
        self.phase -= (total - 1) as f64;
        if self.phase < 0.0 {
            self.phase = 0.0;
        }
        self.prev_sample = input.last().copied();
    }
}

/// Pure, allocation-frugal Silero VAD utterance segmenter.
pub struct VadSegmenter {
    preroll: VecDeque<Vec<f32>>,
    speaking: bool,
    consec_speech: usize,
    silence_chunks: usize,
    active_speech_chunks: usize,
    total_chunks: usize,
    vad_peak: f32,
    eou_unfinished: bool,
    probed_first: bool,
    probed_second: bool,
    probed_third: bool,
    probe_epoch: u64,
    spk_history: VecDeque<f32>,
    mic_env_hist: VecDeque<f32>,
    spk_env_hist: VecDeque<f32>,
    bleed_gain: f32,
    strict_speaker_gate: bool,
    last_corr: f32,
    last_need_mic: f32,
    last_suppress_reason: &'static str,
    consec_cont_speech: usize,
    speech_buf: Vec<f32>,
}

impl VadSegmenter {
    pub fn new() -> Self {
        Self {
            preroll: VecDeque::with_capacity(PREROLL_CHUNKS + 1),
            speaking: false,
            consec_speech: 0,
            silence_chunks: 0,
            active_speech_chunks: 0,
            total_chunks: 0,
            vad_peak: 0.0,
            eou_unfinished: false,
            probed_first: false,
            probed_second: false,
            probed_third: false,
            probe_epoch: 0,
            spk_history: VecDeque::with_capacity(SPK_ENV_CHUNKS),
            mic_env_hist: VecDeque::with_capacity(CORR_WINDOW),
            spk_env_hist: VecDeque::with_capacity(CORR_WINDOW + CORR_MAX_LAG),
            bleed_gain: 0.25,
            strict_speaker_gate: false,
            last_corr: 0.0,
            last_need_mic: 0.0,
            last_suppress_reason: "",
            consec_cont_speech: 0,
            speech_buf: Vec::with_capacity(CHUNK_SAMPLES * 64),
        }
    }

    pub fn set_strict_speaker_gate(&mut self, on: bool) {
        self.strict_speaker_gate = on;
    }

    pub fn last_echo_corr(&self) -> f32 {
        self.last_corr
    }

    pub fn last_need_mic(&self) -> f32 {
        self.last_need_mic
    }

    pub fn last_suppress_reason(&self) -> &'static str {
        self.last_suppress_reason
    }

    pub fn consec_speech(&self) -> usize {
        self.consec_speech
    }

    fn push_corr_samples(&mut self, mic_rms: f32, spk_rms: f32) {
        if self.mic_env_hist.len() >= CORR_WINDOW {
            self.mic_env_hist.pop_front();
        }
        self.mic_env_hist.push_back(mic_rms);
        let spk_cap = CORR_WINDOW + CORR_MAX_LAG;
        if self.spk_env_hist.len() >= spk_cap {
            self.spk_env_hist.pop_front();
        }
        self.spk_env_hist.push_back(if spk_rms.is_finite() { spk_rms } else { 0.0 });
    }

    /// Computes peak normalized Pearson correlation between the recent mic RMS envelope and the
    /// lagged speaker RMS envelope across `0..=CORR_MAX_LAG` (0..=192 ms room + WASAPI latency).
    /// Returns `0.0` for flat/constant envelopes or insufficient history (never `NaN`/`inf`).
    pub fn max_envelope_correlation(&self) -> f32 {
        let n = CORR_WINDOW;
        if self.mic_env_hist.len() < n || self.spk_env_hist.len() < n {
            return 0.0;
        }
        let mut mic_mean = 0.0f32;
        for &m in self.mic_env_hist.iter() {
            if !m.is_finite() {
                return 0.0;
            }
            mic_mean += m;
        }
        mic_mean /= n as f32;

        let mut mic_var = 0.0f32;
        for &m in self.mic_env_hist.iter() {
            let d = m - mic_mean;
            mic_var += d * d;
        }
        if !mic_var.is_finite() || mic_var < 1e-9 {
            return 0.0;
        }

        let spk_len = self.spk_env_hist.len();
        let max_lag = CORR_MAX_LAG.min(spk_len - n);
        let mut best_corr = 0.0f32;

        for lag in 0..=max_lag {
            let s_start = spk_len - n - lag;
            let mut spk_mean = 0.0f32;
            let mut bad = false;
            for k in 0..n {
                let s = self.spk_env_hist[s_start + k];
                if !s.is_finite() {
                    bad = true;
                    break;
                }
                spk_mean += s;
            }
            if bad {
                continue;
            }
            spk_mean /= n as f32;

            let mut cov = 0.0f32;
            let mut spk_var = 0.0f32;
            for k in 0..n {
                let dm = self.mic_env_hist[k] - mic_mean;
                let ds = self.spk_env_hist[s_start + k] - spk_mean;
                cov += dm * ds;
                spk_var += ds * ds;
            }
            if !spk_var.is_finite() || spk_var < 1e-9 {
                continue;
            }
            let denom = (mic_var * spk_var).sqrt();
            if denom.is_finite() && denom > 1e-9 {
                let r = (cov / denom).clamp(0.0, 1.0);
                if r > best_corr {
                    best_corr = r;
                }
            }
        }

        best_corr
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    pub fn total_chunks(&self) -> usize {
        self.total_chunks
    }

    pub fn silence_chunks(&self) -> usize {
        self.silence_chunks
    }

    pub fn probe_epoch(&self) -> u64 {
        self.probe_epoch
    }

    pub fn bleed_gain(&self) -> f32 {
        self.bleed_gain
    }

    pub fn spk_env(&self) -> f32 {
        self.spk_history.iter().copied().fold(0.0f32, f32::max)
    }

    fn update_spk_env(&mut self, spk_rms: f32) -> f32 {
        if self.spk_history.len() >= SPK_ENV_CHUNKS {
            self.spk_history.pop_front();
        }
        self.spk_history.push_back(spk_rms);
        self.spk_env()
    }

    pub fn reset(&mut self) {
        self.speaking = false;
        self.consec_speech = 0;
        self.silence_chunks = 0;
        self.active_speech_chunks = 0;
        self.total_chunks = 0;
        self.vad_peak = 0.0;
        self.eou_unfinished = false;
        self.probed_first = false;
        self.probed_second = false;
        self.probed_third = false;
        self.probe_epoch = self.probe_epoch.wrapping_add(1);
        self.consec_cont_speech = 0;
        self.speech_buf.clear();
    }

    pub fn apply_eou_for_epoch(&mut self, epoch: u64, prob: Option<f32>) -> SegmentEvent {
        if epoch != self.probe_epoch {
            return SegmentEvent::None;
        }
        self.apply_eou(prob)
    }

    pub fn apply_eou(&mut self, prob: Option<f32>) -> SegmentEvent {
        if !self.speaking || !self.probed_first || self.silence_chunks < SILENCE_PROBE_CHUNKS {
            return SegmentEvent::None;
        }
        let threshold = if self.probed_second {
            EOU_REPROBE_THRESHOLD
        } else {
            EOU_FINISH_THRESHOLD
        };
        match prob {
            Some(p) if p.is_finite() && p >= threshold => {
                self.finish_now(EndReason::EouFinished)
            }
            Some(p) if p.is_finite() => {
                self.eou_unfinished = true;
                SegmentEvent::None
            }
            _ => SegmentEvent::None,
        }
    }

    fn finish_now(&mut self, reason: EndReason) -> SegmentEvent {
        let active_chunks = self.active_speech_chunks;
        let vad_peak = self.vad_peak;
        let reprobed = self.eou_unfinished;
        if active_chunks < MIN_SPEECH_CHUNKS {
            self.reset();
            return SegmentEvent::DroppedTooShort {
                active_chunks,
                vad_peak,
            };
        }
        // Carry the unvoiced post-speech tail (starting 192 ms after last voiced frame) into
        // the next segment's preroll so rapid back-to-back clauses never lose consonant onsets.
        let unvoiced_after_guard = self.silence_chunks.saturating_sub(6);
        let carry_chunks = unvoiced_after_guard.min(PREROLL_CHUNKS);
        let carry_samples = carry_chunks * CHUNK_SAMPLES;
        let carry_start = self.speech_buf.len().saturating_sub(carry_samples);
        let carry_tail = self.speech_buf[carry_start..].to_vec();

        let trim_chunks = self.silence_chunks.saturating_sub(TRAILING_KEEP_CHUNKS);
        let trim_samples = trim_chunks * CHUNK_SAMPLES;
        let keep = self.speech_buf.len().saturating_sub(trim_samples);
        self.speech_buf.truncate(keep);
        let audio = std::mem::take(&mut self.speech_buf);
        self.reset();
        for ch in carry_tail.chunks_exact(CHUNK_SAMPLES) {
            self.push_preroll(ch);
        }
        SegmentEvent::SpeechFinished {
            audio,
            reason,
            active_chunks,
            vad_peak,
            reprobed,
        }
    }

    pub fn take_speech_buf(&mut self) -> Vec<f32> {
        let buf = std::mem::take(&mut self.speech_buf);
        self.reset();
        buf
    }

    pub fn take_preroll_flat(&mut self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.preroll.len() * CHUNK_SAMPLES);
        for chunk in self.preroll.drain(..) {
            out.extend_from_slice(&chunk);
        }
        out
    }

    fn push_preroll(&mut self, chunk: &[f32]) {
        let mut slot = if self.preroll.len() >= PREROLL_CHUNKS {
            self.preroll.pop_front().unwrap_or_else(|| Vec::with_capacity(CHUNK_SAMPLES))
        } else {
            Vec::with_capacity(CHUNK_SAMPLES)
        };
        slot.clear();
        slot.extend_from_slice(chunk);
        self.preroll.push_back(slot);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn push_chunk(
        &mut self,
        chunk: &[f32],
        vad_prob: f32,
        mic_rms: f32,
        spk_rms: f32,
    ) -> SegmentEvent {
        self.push_chunk_inner(chunk, vad_prob, mic_rms, spk_rms, None)
    }

    pub fn push_chunk_with_aec(
        &mut self,
        clean_chunk: &[f32],
        vad_prob: f32,
        aec: AecMetrics,
    ) -> SegmentEvent {
        self.push_chunk_inner(clean_chunk, vad_prob, aec.clean_rms, aec.spk_rms, Some(aec))
    }

    fn push_chunk_inner(
        &mut self,
        chunk: &[f32],
        vad_prob: f32,
        mic_rms: f32,
        spk_rms: f32,
        aec: Option<AecMetrics>,
    ) -> SegmentEvent {
        debug_assert_eq!(chunk.len(), CHUNK_SAMPLES);

        // Guard against NaN/inf poisoning or failing the speaker gate open.
        if !vad_prob.is_finite() || !mic_rms.is_finite() {
            return SegmentEvent::None;
        }
        let spk_non_finite = !spk_rms.is_finite();
        let spk_clean = if spk_non_finite { 0.0 } else { spk_rms };
        let corr_mic = aec.map_or(mic_rms, |m| m.raw_mic_rms);
        self.push_corr_samples(corr_mic, spk_clean);
        let spk_env = self.update_spk_env(spk_clean).max(aec.map_or(0.0, |m| m.spk_env));
        let speaker_active = spk_non_finite || spk_env > SPEAKER_GATE_RMS;
        let bleed_thresh = (self.bleed_gain * BLEED_MARGIN).max(SPEAKER_BLEED_RATIO);

        if !self.speaking {
            let is_speech = vad_prob >= VAD_START_PROB && mic_rms >= MIC_RMS_GATE;
            let raw_is_speech = vad_prob >= VAD_START_PROB && corr_mic >= MIC_RMS_GATE;

            if speaker_active {
                let echo_corr = if spk_non_finite {
                    1.0
                } else {
                    self.max_envelope_correlation()
                };
                self.last_corr = echo_corr;
                let need_mic = if aec.is_some() {
                    AEC_START_MIN_CLEAN_MIC
                } else {
                    (spk_env * bleed_thresh).max(SPEAKER_OVERRIDE_MIN_MIC)
                };
                self.last_need_mic = need_mic;

                let (can_override, suppress_reason) = if self.strict_speaker_gate {
                    (false, "strict")
                } else if spk_non_finite {
                    (false, "spk_nan")
                } else if let Some(m) = aec {
                    // Post-AEC gate: speaker waveform has already been subtracted and subband-suppressed.
                    let corr_ok = echo_corr < CORR_ECHO_THRESHOLD
                        || (m.nearend_dominant() && m.nearend_bands >= 5 && m.clean_rms >= 0.045);
                    if !corr_ok {
                        (false, "corr")
                    } else if !m.nearend_dominant() {
                        (false, "aec_echo")
                    } else if m.clean_rms < AEC_START_MIN_CLEAN_MIC {
                        (false, "aec_mic")
                    } else if vad_prob < AEC_START_MIN_VAD {
                        (false, "vad")
                    } else {
                        (true, "")
                    }
                } else {
                    // Fallback scalar gate (used by unit tests / no-AEC callers).
                    let correlated_echo = echo_corr >= CORR_ECHO_THRESHOLD;
                    if correlated_echo && mic_rms < need_mic {
                        (false, "corr+ratio")
                    } else if correlated_echo {
                        (false, "corr")
                    } else if mic_rms < SPEAKER_OVERRIDE_MIN_MIC
                        && mic_rms >= spk_env * bleed_thresh
                    {
                        (false, "min_mic")
                    } else if mic_rms < spk_env * bleed_thresh {
                        (false, "ratio")
                    } else if vad_prob < VAD_START_PROB {
                        (false, "vad")
                    } else {
                        (true, "")
                    }
                };

                if !can_override {
                    self.last_suppress_reason = suppress_reason;
                    // Only adapt `bleed_gain` on confident speaker-only frames (avoids latching onto
                    // user voice or quiet-speaker noise spikes).
                    let confident_speaker_only = !spk_non_finite
                        && spk_env >= BLEED_ADAPT_MIN_SPK
                        && (vad_prob < VAD_CONT_PROB || echo_corr >= CORR_ECHO_THRESHOLD);
                    if confident_speaker_only {
                        let ratio = (corr_mic / spk_env).clamp(0.0, BLEED_GAIN_MAX);
                        if ratio > self.bleed_gain {
                            self.bleed_gain = self.bleed_gain * 0.80 + ratio * 0.20;
                        } else {
                            self.bleed_gain = (self.bleed_gain * 0.9995).max(0.20);
                        }
                    }
                    // Strict reset so intermittent resonant spikes never ratchet into a trigger.
                    self.consec_speech = 0;
                    self.push_preroll(chunk);
                    if raw_is_speech {
                        return SegmentEvent::Suppressed {
                            mic_rms,
                            spk_rms: spk_env,
                            vad_prob,
                        };
                    }
                    return SegmentEvent::None;
                }
            } else {
                self.last_corr = 0.0;
                self.last_need_mic = 0.0;
                self.last_suppress_reason = "";
                // Gently relax `bleed_gain` back toward baseline (0.25) during silence so turning
                // speakers down/off never leaves `bleed_gain` permanently latched high.
                if self.bleed_gain > 0.25 {
                    self.bleed_gain = (self.bleed_gain * 0.998).max(0.25);
                }
            }

            if is_speech {
                self.consec_speech += 1;
                let required_consec = if speaker_active {
                    START_CONSEC_SPEAKER_CHUNKS
                } else {
                    START_CONSEC_CHUNKS
                };
                if self.consec_speech >= required_consec {
                    self.speaking = true;
                    self.silence_chunks = 0;
                    self.consec_cont_speech = 0;
                    self.active_speech_chunks = self.consec_speech;
                    self.probe_epoch = self.probe_epoch.wrapping_add(1);
                    self.vad_peak = vad_prob;
                    self.speech_buf.clear();

                    let preroll_chunks = self.preroll.len();
                    for p in &self.preroll {
                        self.speech_buf.extend_from_slice(p);
                    }
                    self.speech_buf.extend_from_slice(chunk);
                    self.total_chunks = preroll_chunks + 1;
                    self.preroll.clear();

                    return SegmentEvent::SpeechStarted {
                        mic_rms,
                        spk_rms: spk_env,
                        vad_prob,
                        preroll_chunks,
                    };
                }
                self.push_preroll(chunk);
                return SegmentEvent::None;
            }

            self.consec_speech = 0;
            self.push_preroll(chunk);
            return SegmentEvent::None;
        }

        // Currently speaking
        self.speech_buf.extend_from_slice(chunk);
        self.total_chunks += 1;
        if vad_prob > self.vad_peak {
            self.vad_peak = vad_prob;
        }

        let frame_is_speech = if let Some(m) = aec {
            if speaker_active {
                vad_prob >= VAD_CONT_PROB
                    && m.clean_rms >= MIC_RMS_GATE * 0.8
                    && m.clean_rms >= m.raw_mic_rms * 0.35
            } else {
                vad_prob >= VAD_CONT_QUIET_PROB && mic_rms >= MIC_RMS_GATE * 0.5
            }
        } else {
            let speaker_bleed_only = speaker_active && mic_rms < spk_env * bleed_thresh;
            if speaker_active {
                !speaker_bleed_only && vad_prob >= VAD_CONT_PROB && mic_rms >= MIC_RMS_GATE * 0.6
            } else {
                vad_prob >= VAD_CONT_QUIET_PROB && mic_rms >= MIC_RMS_GATE * 0.5
            }
        };
        if frame_is_speech {
            if speaker_active {
                self.consec_cont_speech += 1;
                if self.consec_cont_speech >= CONT_DEBOUNCE_SPEAKER {
                    self.silence_chunks = 0;
                    self.eou_unfinished = false;
                    self.probed_first = false;
                    self.probed_second = false;
                    self.probed_third = false;
                    self.probe_epoch = self.probe_epoch.wrapping_add(1);
                    self.active_speech_chunks += 1;
                } else {
                    self.silence_chunks += 1;
                }
            } else {
                self.consec_cont_speech = 0;
                self.silence_chunks = 0;
                self.eou_unfinished = false;
                self.probed_first = false;
                self.probed_second = false;
                self.probed_third = false;
                self.probe_epoch = self.probe_epoch.wrapping_add(1);
                self.active_speech_chunks += 1;
            }
        } else {
            self.consec_cont_speech = 0;
            self.silence_chunks += 1;
        }

        if self.total_chunks >= SOFT_MAX_UTTERANCE_CHUNKS
            && self.silence_chunks >= SOFT_SPLIT_SILENCE_CHUNKS
        {
            return self.finish_now(EndReason::MaxDuration);
        }

        if self.total_chunks >= MAX_UTTERANCE_CHUNKS {
            let carry_samples = 10 * CHUNK_SAMPLES;
            let carry_start = self.speech_buf.len().saturating_sub(carry_samples);
            let carry_tail = self.speech_buf[carry_start..].to_vec();
            let audio = std::mem::take(&mut self.speech_buf);
            let active_chunks = self.active_speech_chunks;
            let vad_peak = self.vad_peak;
            self.reset();
            for ch in carry_tail.chunks_exact(CHUNK_SAMPLES) {
                self.push_preroll(ch);
            }
            return SegmentEvent::SpeechFinished {
                audio,
                reason: EndReason::MaxDuration,
                active_chunks,
                vad_peak,
                reprobed: false,
            };
        }

        let effective_end_chunks = if self.eou_unfinished {
            SILENCE_MAX_CHUNKS
        } else {
            SILENCE_FALLBACK_CHUNKS
        };

        if self.silence_chunks >= effective_end_chunks {
            return self.finish_now(EndReason::Silence);
        }

        if self.active_speech_chunks >= MIN_SPEECH_CHUNKS {
            let should_probe = (!self.probed_first && self.silence_chunks >= SILENCE_PROBE_CHUNKS)
                || (self.eou_unfinished
                    && !self.probed_second
                    && self.silence_chunks >= SILENCE_REPROBE_CHUNKS)
                || (self.eou_unfinished
                    && !self.probed_third
                    && self.silence_chunks >= SILENCE_THIRD_PROBE_CHUNKS);
            if should_probe {
                if !self.probed_first {
                    self.probed_first = true;
                } else if !self.probed_second {
                    self.probed_second = true;
                } else {
                    self.probed_third = true;
                }
                let start = self.speech_buf.len().saturating_sub(EOU_WINDOW_SAMPLES);
                return SegmentEvent::PauseProbe {
                    audio_tail: self.speech_buf[start..].to_vec(),
                    silence_chunks: self.silence_chunks,
                };
            }
        }

        SegmentEvent::None
    }
}

/// Passive WASAPI loopback monitor on the default output device.
/// Audio callback is strictly lock-free and allocation-free.
/// Packs `(timestamp_ms << 32) | rms_bits` into a single `AtomicU64` so reads are always coherent,
/// and mirrors mono samples into a lock-free SPSC ring for real-time AEC subtraction.
struct LoopbackMonitor {
    _stream: Stream,
    packed: Arc<AtomicU64>,
    ring: Arc<SpkSampleRing>,
    sample_rate: u32,
    epoch: Instant,
    device_name: String,
    errored: Arc<AtomicBool>,
}

impl LoopbackMonitor {
    #[inline]
    fn pack(ts_ms: u64, rms: f32) -> u64 {
        let ts = ts_ms.max(1).min(u32::MAX as u64);
        let rms_bits = if rms.is_finite() { rms.max(0.0) } else { 0.0 }.to_bits();
        (ts << 32) | (rms_bits as u64)
    }

    fn start(epoch: Instant, debug_logger: Arc<DebugLogger>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No default output device found".to_string())?;
        let device_name = device.name().unwrap_or_default();
        let supported = device
            .default_output_config()
            .map_err(|e| format!("Failed to query output config: {e}"))?;

        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate.0;
        let channels = config.channels.max(1) as usize;

        let packed = Arc::new(AtomicU64::new(0));
        let packed_cb = Arc::clone(&packed);
        let ring = Arc::new(SpkSampleRing::new(sample_rate));
        let ring_cb = Arc::clone(&ring);
        let err_logged = Arc::new(AtomicBool::new(false));
        let errored = Arc::new(AtomicBool::new(false));
        let errored_cb = Arc::clone(&errored);

        let err_fn = move |err| {
            errored_cb.store(true, Ordering::Release);
            if !err_logged.swap(true, Ordering::AcqRel) {
                debug_logger.log("LOOPBACK_ERROR", &format!("err={err:?}"));
            }
        };

        let stream = match sample_format {
            SampleFormat::F32 => device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    let rms = ring_cb.push_mono_f32(data, channels);
                    let ts = epoch.elapsed().as_millis() as u64 + 1;
                    packed_cb.store(Self::pack(ts, rms), Ordering::Relaxed);
                },
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    let rms = ring_cb.push_mono_i16(data, channels);
                    let ts = epoch.elapsed().as_millis() as u64 + 1;
                    packed_cb.store(Self::pack(ts, rms), Ordering::Relaxed);
                },
                err_fn,
                None,
            ),
            SampleFormat::U16 => device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    let rms = ring_cb.push_mono_u16(data, channels);
                    let ts = epoch.elapsed().as_millis() as u64 + 1;
                    packed_cb.store(Self::pack(ts, rms), Ordering::Relaxed);
                },
                err_fn,
                None,
            ),
            other => return Err(format!("Unsupported loopback format: {other:?}")),
        }
        .map_err(|e| format!("Failed to open loopback stream: {e}"))?;

        stream
            .play()
            .map_err(|e| format!("Failed to start loopback stream: {e}"))?;

        Ok(Self {
            _stream: stream,
            packed,
            ring,
            sample_rate,
            epoch,
            device_name,
            errored,
        })
    }

    fn has_errored(&self) -> bool {
        self.errored.load(Ordering::Acquire)
    }

    fn device_name(&self) -> &str {
        &self.device_name
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn is_fresh(&self, max_age_ms: u64) -> bool {
        let ts = self.packed.load(Ordering::Relaxed) >> 32;
        if ts == 0 {
            return false;
        }
        let now = self.epoch.elapsed().as_millis() as u64 + 1;
        now.saturating_sub(ts) <= max_age_ms
    }

    fn drain_samples(&self, out: &mut Vec<f32>) -> usize {
        self.ring.drain_into(out)
    }

    fn current_rms(&self) -> f32 {
        let p = self.packed.load(Ordering::Relaxed);
        let ts = p >> 32;
        if ts == 0 {
            return 0.0;
        }
        let now = self.epoch.elapsed().as_millis() as u64 + 1;
        if now.saturating_sub(ts) > LOOPBACK_STALE_MS {
            0.0
        } else {
            f32::from_bits(p as u32)
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn calc_rms_f32(data: &[f32], channels: usize) -> f32 {
    if data.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if channels == 1 {
        for &s in data {
            if s.is_finite() {
                sum_sq += s * s;
                count += 1;
            }
        }
    } else {
        let inv = 1.0 / channels as f32;
        for frame in data.chunks_exact(channels) {
            let s = frame.iter().copied().sum::<f32>() * inv;
            if s.is_finite() {
                sum_sq += s * s;
                count += 1;
            }
        }
    }
    if count > 0 {
        (sum_sq / count as f32).sqrt()
    } else {
        0.0
    }
}

/// Downmixes to mono and returns RMS in a single pass, writing into a reusable `Vec<f32>`.
fn downmix_and_rms_f32(data: &[f32], channels: usize, out: &mut Vec<f32>) -> f32 {
    out.clear();
    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if channels == 1 {
        out.reserve(data.len());
        for &s in data {
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    } else {
        let inv = 1.0 / channels as f32;
        out.reserve(data.len() / channels);
        for frame in data.chunks_exact(channels) {
            let s = frame.iter().copied().sum::<f32>() * inv;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    }
    if count > 0 {
        (sum_sq / count as f32).sqrt()
    } else {
        0.0
    }
}

fn downmix_and_rms_i16(data: &[i16], channels: usize, out: &mut Vec<f32>) -> f32 {
    out.clear();
    let scale = 1.0 / (i16::MAX as f32 + 1.0);
    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if channels == 1 {
        out.reserve(data.len());
        for &r in data {
            let s = r as f32 * scale;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    } else {
        let inv = scale / channels as f32;
        out.reserve(data.len() / channels);
        for frame in data.chunks_exact(channels) {
            let s = frame.iter().map(|&r| r as f32).sum::<f32>() * inv;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    }
    if count > 0 {
        (sum_sq / count as f32).sqrt()
    } else {
        0.0
    }
}

fn downmix_and_rms_u16(data: &[u16], channels: usize, out: &mut Vec<f32>) -> f32 {
    out.clear();
    let scale = 1.0 / 32768.0;
    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if channels == 1 {
        out.reserve(data.len());
        for &r in data {
            let s = (r as f32 - 32768.0) * scale;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    } else {
        let inv = scale / channels as f32;
        out.reserve(data.len() / channels);
        for frame in data.chunks_exact(channels) {
            let s = frame.iter().map(|&r| r as f32 - 32768.0).sum::<f32>() * inv;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    }
    if count > 0 {
        (sum_sq / count as f32).sqrt()
    } else {
        0.0
    }
}

fn post_hf_state(hwnd_raw: isize, code: usize, flag: isize) {
    let hwnd = hwnd_raw as HWND;
    if hwnd.is_null() {
        return;
    }
    unsafe {
        PostMessageW(hwnd, WM_APP_HF_STATE, code, flag);
    }
}

pub struct HandsFreeHandle {
    stop_flag: Arc<AtomicBool>,
    level_bits: Arc<AtomicU32>,
    manual_mode: Arc<AtomicBool>,
    manual_audio: Arc<Mutex<Vec<f32>>>,
    take_preroll_flag: Arc<AtomicBool>,
    runtime_cfg: Arc<Mutex<HandsFreeRuntimeCfg>>,
    join: Option<JoinHandle<()>>,
}

impl HandsFreeHandle {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        models_dir: PathBuf,
        initial_cfg: HandsFreeRuntimeCfg,
        worker_tx: Sender<EngineCmd>,
        notify_hwnd: Arc<AtomicIsize>,
        debug_logger: Arc<DebugLogger>,
        pending_hf_jobs: Arc<AtomicUsize>,
        chatter_strikes: Arc<AtomicUsize>,
    ) -> Result<Self, String> {
        let vad_path = models_dir.join("silero_vad.onnx");
        let vad_bytes = std::fs::read(&vad_path)
            .map_err(|e| format!("Failed to read {}: {e}", vad_path.display()))?;
        let vad = tinyasr::Vad::from_onnx(&vad_bytes)
            .map_err(|e| format!("Failed to initialize Silero VAD: {e}"))?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let manual_mode = Arc::new(AtomicBool::new(false));
        let manual_audio = Arc::new(Mutex::new(Vec::new()));
        let take_preroll_flag = Arc::new(AtomicBool::new(false));
        let runtime_cfg = Arc::new(Mutex::new(initial_cfg.clone()));

        let stop_t = Arc::clone(&stop_flag);
        let level_cb = Arc::clone(&level_bits);
        let level_t = Arc::clone(&level_bits);
        let manual_t = Arc::clone(&manual_mode);
        let manual_buf_t = Arc::clone(&manual_audio);
        let preroll_t = Arc::clone(&take_preroll_flag);
        let cfg_t = Arc::clone(&runtime_cfg);

        // Pre-allocated recycled buffer pool eliminates steady-state heap allocations in the RT audio callback.
        let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<f32>>(SLOT_POOL_COUNT);
        let (free_tx, free_rx) = mpsc::sync_channel::<Vec<f32>>(SLOT_POOL_COUNT);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

        let join = thread::Builder::new()
            .name("tinyjarvis-handsfree".to_string())
            .spawn(move || {
                let host = cpal::default_host();
                let device = match host.default_input_device() {
                    Some(d) => d,
                    None => {
                        let _ = ready_tx.send(Err("No default microphone found".to_string()));
                        return;
                    }
                };
                let supported = match device.default_input_config() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("Failed to query microphone config: {e}")));
                        return;
                    }
                };
                let sample_format = supported.sample_format();
                let stream_cfg: StreamConfig = supported.into();
                let src_rate = stream_cfg.sample_rate.0;
                let channels = stream_cfg.channels.max(1) as usize;
                let slot_cap = (src_rate as usize / 20).max(512); // ~50 ms per slot
                for _ in 0..SLOT_POOL_COUNT {
                    let _ = free_tx.try_send(Vec::with_capacity(slot_cap));
                }

                let mic_err_logger = Arc::clone(&debug_logger);
                let mic_err_logged = Arc::new(AtomicBool::new(false));
                let err_fn = move |err| {
                    if !mic_err_logged.swap(true, Ordering::AcqRel) {
                        mic_err_logger.log("MIC_ERROR", &format!("err={err:?}"));
                    }
                };

                let free_tx_cb = free_tx.clone();
                let mic_stream_res = match sample_format {
                    SampleFormat::F32 => device.build_input_stream(
                        &stream_cfg,
                        move |data: &[f32], _| {
                            let Ok(mut slot) = free_rx.try_recv() else {
                                return;
                            };
                            let rms = downmix_and_rms_f32(data, channels, &mut slot);
                            level_cb.store(compute_level(rms).to_bits(), Ordering::Relaxed);
                            if let Err(mpsc::TrySendError::Full(buf)) = audio_tx.try_send(slot) {
                                let _ = free_tx_cb.try_send(buf);
                            }
                        },
                        err_fn,
                        None,
                    ),
                    SampleFormat::I16 => device.build_input_stream(
                        &stream_cfg,
                        move |data: &[i16], _| {
                            let Ok(mut slot) = free_rx.try_recv() else {
                                return;
                            };
                            let rms = downmix_and_rms_i16(data, channels, &mut slot);
                            level_cb.store(compute_level(rms).to_bits(), Ordering::Relaxed);
                            if let Err(mpsc::TrySendError::Full(buf)) = audio_tx.try_send(slot) {
                                let _ = free_tx_cb.try_send(buf);
                            }
                        },
                        err_fn,
                        None,
                    ),
                    SampleFormat::U16 => device.build_input_stream(
                        &stream_cfg,
                        move |data: &[u16], _| {
                            let Ok(mut slot) = free_rx.try_recv() else {
                                return;
                            };
                            let rms = downmix_and_rms_u16(data, channels, &mut slot);
                            level_cb.store(compute_level(rms).to_bits(), Ordering::Relaxed);
                            if let Err(mpsc::TrySendError::Full(buf)) = audio_tx.try_send(slot) {
                                let _ = free_tx_cb.try_send(buf);
                            }
                        },
                        err_fn,
                        None,
                    ),
                    other => {
                        let _ = ready_tx.send(Err(format!(
                            "Unsupported microphone sample format: {other:?}"
                        )));
                        return;
                    }
                };
                let mic_stream = match mic_stream_res {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!(
                            "Failed to open hands-free microphone stream: {e}"
                        )));
                        return;
                    }
                };
                if let Err(e) = mic_stream.play() {
                    let _ = ready_tx.send(Err(format!(
                        "Failed to start hands-free microphone stream: {e}"
                    )));
                    return;
                }

                let epoch = Instant::now();
                let mut loopback = match LoopbackMonitor::start(epoch, Arc::clone(&debug_logger)) {
                    Ok(m) => Some(m),
                    Err(err) => {
                        debug_logger.log("LOOPBACK_UNAVAILABLE", &format!("reason={err:?}"));
                        None
                    }
                };
                let mut last_loopback_retry = Instant::now() - Duration::from_secs(5);
                let mut loopback_retry_logged = false;

                debug_logger.log(
                    "HANDS_FREE_ARMED",
                    &format!(
                        "src_rate={src_rate} ch={channels} loopback={} auto_pause={}",
                        loopback.is_some(),
                        initial_cfg.auto_pause_media
                    ),
                );
                let _ = ready_tx.send(Ok(()));

                // Speech-triggered media auto-pause/resume state (zero extra crates/RAM).
                let mut paused_by_us = false;
                let mut pause_sent_at: Option<Instant> = None;
                let mut resume_at: Option<Instant> = None;
                let mut last_resumed_at: Option<Instant> = None;
                let mut was_manual = false;

                let mut resampler = LinearResampler::new(src_rate, TARGET_SAMPLE_RATE);
                let mut spk_resampler = LinearResampler::new(
                    loopback.as_ref().map_or(TARGET_SAMPLE_RATE, |m| m.sample_rate()),
                    TARGET_SAMPLE_RATE,
                );
                let mut aec = AecProcessor::new();
                let mut spk_raw_scratch: Vec<f32> = Vec::with_capacity(4096);
                let mut pending_spk_16k: Vec<f32> = Vec::with_capacity(CHUNK_SAMPLES * 8);
                let mut clean_chunk = [0.0f32; CHUNK_SAMPLES];
                let mut vad_state = tinyasr::VadState::new();
                let mut segmenter = VadSegmenter::new();
                let mut pending_16k: Vec<f32> = Vec::with_capacity(CHUNK_SAMPLES * 4);
                let mut pending_eou: Option<(u64, mpsc::Receiver<Option<f32>>)> = None;
                let mut last_monitor = Instant::now();
                let mut last_suppress_log = Instant::now() - SUPPRESS_LOG_COOLDOWN;
                let mut last_activity = Instant::now();
                let mut last_input_tick = output::last_user_input_tick();
                let mut utterance_non_text = false;
                let mut monitor_mic_max = 0.0f32;
                let mut monitor_raw_mic_max = 0.0f32;
                let mut monitor_spk_max = 0.0f32;
                let mut monitor_vad_max = 0.0f32;
                let mut monitor_corr_max = 0.0f32;
                let mut monitor_erle_max = 0.0f32;
                let mut monitor_nbands_max = 0u8;

                let dispatch_finished = |audio: Vec<f32>,
                                         reason: EndReason,
                                         active_chunks: usize,
                                         vad_peak: f32,
                                         skip_paste_if_plain: bool| {
                    let dur_ms = (audio.len() * 1000) / TARGET_SAMPLE_RATE as usize;
                    let pending = pending_hf_jobs.load(Ordering::Acquire);
                    if pending >= MAX_PENDING_HF_JOBS {
                        debug_logger.log(
                            "SPEECH_DROPPED",
                            &format!(
                                "reason=worker_busy pending={pending} dur_ms={dur_ms}"
                            ),
                        );
                        post_hf_state(
                            notify_hwnd.load(Ordering::Acquire),
                            HF_STATE_SPEECH_END,
                            0,
                        );
                        return;
                    }

                    let cfg = cfg_t.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    debug_logger.log(
                        "SPEECH_END",
                        &format!(
                            "reason={} dur_ms={dur_ms} active_ms={} vad_peak={vad_peak:.2}",
                            reason.as_str(),
                            active_chunks * 32
                        ),
                    );
                    pending_hf_jobs.fetch_add(1, Ordering::AcqRel);
                    let sent = worker_tx.send(EngineCmd::Transcribe {
                        audio,
                        lang_mode: cfg.lang_mode,
                        lid_langs: cfg.lid_langs,
                        output_mode: cfg.output_mode,
                        smart_format: cfg.smart_format,
                        flow_launcher_enabled: cfg.flow_launcher_enabled,
                        flow_launcher_hotkey: cfg.flow_launcher_hotkey,
                        flow_launcher_wake_words: cfg.flow_launcher_wake_words,
                        skip_paste_if_plain,
                        source: TranscribeSource::HandsFree,
                    });
                    if sent.is_err() {
                        pending_hf_jobs.fetch_sub(1, Ordering::AcqRel);
                        post_hf_state(
                            notify_hwnd.load(Ordering::Acquire),
                            HF_STATE_SPEECH_END,
                            0,
                        );
                    } else {
                        post_hf_state(
                            notify_hwnd.load(Ordering::Acquire),
                            HF_STATE_SPEECH_END,
                            1,
                        );
                    }
                };

                while !stop_t.load(Ordering::Acquire) {
                    // Fast auto-reconnect if WASAPI loopback hit DeviceNotAvailable / stream error.
                    if loopback.as_ref().is_some_and(|m| m.has_errored())
                        && last_loopback_retry.elapsed() >= Duration::from_secs(1)
                    {
                        last_loopback_retry = Instant::now();
                        loopback = None;
                        match LoopbackMonitor::start(epoch, Arc::clone(&debug_logger)) {
                            Ok(m) => {
                                loopback_retry_logged = false;
                                aec.reset();
                                spk_resampler = LinearResampler::new(m.sample_rate(), TARGET_SAMPLE_RATE);
                                pending_spk_16k.clear();
                                debug_logger.log("LOOPBACK_RECONNECTED", "reason=errored");
                                loopback = Some(m);
                            }
                            Err(err) => {
                                if !loopback_retry_logged {
                                    loopback_retry_logged = true;
                                    debug_logger.log(
                                        "LOOPBACK_RECONNECT_FAILED",
                                        &format!("reason={err:?}"),
                                    );
                                }
                            }
                        }
                    }

                    // Non-blocking verification that a speech-triggered pause actually silenced speakers.
                    if paused_by_us
                        && let Some(t) = pause_sent_at
                        && t.elapsed() >= Duration::from_millis(MEDIA_PAUSE_VERIFY_MS)
                    {
                        pause_sent_at = None;
                        let current_spk = loopback.as_ref().map_or(0.0, |m| m.current_rms());
                        if current_spk > SPEAKER_GATE_RMS {
                            paused_by_us = false;
                            resume_at = None;
                            debug_logger.log(
                                "MEDIA_AUTO_PAUSE_IGNORED",
                                &format!("spk_rms={current_spk:.4}"),
                            );
                        } else {
                            debug_logger.log("MEDIA_AUTO_PAUSE_CONFIRMED", "spk_rms=0");
                        }
                    }

                    // Auto-resume media after the grace window if user stopped speaking.
                    if paused_by_us
                        && !segmenter.is_speaking()
                        && segmenter.consec_speech() == 0
                        && !manual_t.load(Ordering::Acquire)
                        && let Some(at) = resume_at
                        && Instant::now() >= at
                    {
                        resume_at = None;
                        let auto_pause_still_on = cfg_t
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .auto_pause_media;
                        if auto_pause_still_on
                            && loopback
                                .as_ref()
                                .is_none_or(|lb| lb.current_rms() <= SPEAKER_GATE_RMS)
                            && output::send_media_play_pause().is_ok()
                        {
                            last_resumed_at = Some(Instant::now());
                            debug_logger.log("MEDIA_AUTO_RESUME", "trigger=idle_grace");
                        }
                        paused_by_us = false;
                    }

                    // Drain already-queued mic audio BEFORE polling any in-flight EOU result so
                    // resumed speech cancels stale probes instead of getting sliced mid-syllable.
                    let mono = match audio_rx.try_recv() {
                        Ok(buf) => buf,
                        Err(mpsc::TryRecvError::Disconnected) => break,
                        Err(mpsc::TryRecvError::Empty) => {
                            if let Some((probe_epoch, rx)) = pending_eou.as_ref() {
                                let probe_epoch = *probe_epoch;
                                match rx.try_recv() {
                                    Ok(prob) => {
                                        pending_eou = None;
                                        match segmenter.apply_eou_for_epoch(probe_epoch, prob) {
                                            SegmentEvent::SpeechFinished {
                                                audio,
                                                reason,
                                                active_chunks,
                                                vad_peak,
                                                reprobed,
                                            } => {
                                                if paused_by_us {
                                                    let grace = if reason == EndReason::EouFinished && !reprobed {
                                                        MEDIA_RESUME_GRACE_FAST
                                                    } else {
                                                        MEDIA_RESUME_GRACE_PATIENT
                                                    };
                                                    resume_at = Some(Instant::now() + grace);
                                                }
                                                dispatch_finished(audio, reason, active_chunks, vad_peak, utterance_non_text);
                                                utterance_non_text = false;
                                            }
                                            SegmentEvent::DroppedTooShort {
                                                active_chunks,
                                                vad_peak,
                                            } => {
                                                if paused_by_us {
                                                    resume_at = Some(Instant::now() + MEDIA_RESUME_GRACE_FAST);
                                                }
                                                debug_logger.log(
                                                    "SPEECH_DROPPED",
                                                    &format!(
                                                        "reason=too_short active_ms={} vad_peak={vad_peak:.2}",
                                                        active_chunks * 32
                                                    ),
                                                );
                                                post_hf_state(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    HF_STATE_SPEECH_END,
                                                    0,
                                                );
                                            }
                                            _ => {}
                                        }
                                    }
                                    Err(mpsc::TryRecvError::Disconnected) => {
                                        pending_eou = None;
                                    }
                                    Err(mpsc::TryRecvError::Empty) => {}
                                }
                            }
                            match audio_rx.recv_timeout(Duration::from_millis(50)) {
                                Ok(buf) => buf,
                                Err(RecvTimeoutError::Timeout) => {
                                    if last_monitor.elapsed() >= MONITOR_INTERVAL {
                                        let spk_rms = loopback.as_ref().map_or(0.0, |m| m.current_rms());
                                        debug_logger.log(
                                            "MONITOR",
                                            &format!(
                                                "mic_rms_max={monitor_mic_max:.4} raw_mic={monitor_raw_mic_max:.4} spk_rms_max={:.4} spk_env={:.4} bleed_gain={:.2} erle_db={monitor_erle_max:.1} nbands={monitor_nbands_max} vad_max={monitor_vad_max:.2} corr_max={monitor_corr_max:.2} speaking={}",
                                                monitor_spk_max.max(spk_rms),
                                                segmenter.spk_env(),
                                                segmenter.bleed_gain(),
                                                segmenter.is_speaking()
                                            ),
                                        );
                                        last_monitor = Instant::now();
                                        monitor_mic_max = 0.0;
                                        monitor_raw_mic_max = 0.0;
                                        monitor_spk_max = 0.0;
                                        monitor_vad_max = 0.0;
                                        monitor_corr_max = 0.0;
                                        monitor_erle_max = 0.0;
                                        monitor_nbands_max = 0;
                                    }
                                    continue;
                                }
                                Err(RecvTimeoutError::Disconnected) => break,
                            }
                        }
                    };

                    // Resample into persistent 16 kHz staging buffer (keeps leftover sub-chunk samples),
                    // then immediately return the slot to the audio callback pool.
                    resampler.process(&mono, &mut pending_16k);
                    let _ = free_tx.try_send(mono);

                    // Drain and resample speaker loopback waveform in lockstep for real-time AEC.
                    if let Some(lb) = loopback.as_ref() {
                        spk_raw_scratch.clear();
                        if lb.drain_samples(&mut spk_raw_scratch) > 0 {
                            spk_resampler.process(&spk_raw_scratch, &mut pending_spk_16k);
                        }
                    }
                    let lb_fresh = loopback.as_ref().is_some_and(|lb| lb.is_fresh(80));
                    if lb_fresh {
                        if pending_spk_16k.len() > pending_16k.len() + 2048 {
                            let drop_n = pending_spk_16k.len() - (pending_16k.len() + 256);
                            pending_spk_16k.drain(..drop_n);
                        }
                        let err = (pending_spk_16k.len() as f64) - (pending_16k.len() as f64 + 128.0);
                        let nom = spk_resampler.nominal_step();
                        spk_resampler.set_step(nom * (1.0 + (err * 5e-6).clamp(-0.002, 0.002)));
                        if !manual_t.load(Ordering::Acquire)
                            && pending_16k.len() >= CHUNK_SAMPLES
                            && pending_spk_16k.len() < CHUNK_SAMPLES
                        {
                            if pending_16k.len() < CHUNK_SAMPLES * 3 {
                                continue;
                            }
                            pending_spk_16k.resize(CHUNK_SAMPLES, 0.0);
                        }
                    } else {
                        spk_resampler.set_step(spk_resampler.nominal_step());
                        if pending_spk_16k.len() < pending_16k.len() {
                            pending_spk_16k.resize(pending_16k.len(), 0.0);
                        }
                    }

                    // If user triggered manual Hold/Toggle hotkey while armed, route audio there.
                    if manual_t.load(Ordering::Acquire) {
                        was_manual = true;
                        pending_eou = None;
                        resume_at = None;
                        let auto_pause = cfg_t
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .auto_pause_media;
                        let mut mb = manual_buf_t.lock().unwrap_or_else(|e| e.into_inner());
                        if preroll_t.swap(false, Ordering::AcqRel) {
                            if segmenter.is_speaking() {
                                // Preserve active utterance instead of dropping it on manual takeover.
                                let in_progress = segmenter.take_speech_buf();
                                mb.extend_from_slice(&in_progress);
                                post_hf_state(
                                    notify_hwnd.load(Ordering::Acquire),
                                    HF_STATE_SPEECH_END,
                                    0,
                                );
                            } else {
                                let preroll = segmenter.take_preroll_flat();
                                mb.extend_from_slice(&preroll);
                            }
                            let spk_now = loopback
                                .as_ref()
                                .map_or(0.0, |m| m.current_rms())
                                .max(segmenter.spk_env());
                            if auto_pause && !paused_by_us && spk_now > SPEAKER_GATE_RMS {
                                if output::send_media_play_pause().is_ok() {
                                    paused_by_us = true;
                                    pause_sent_at = Some(Instant::now());
                                    last_resumed_at = None;
                                    debug_logger.log(
                                        "MEDIA_AUTO_PAUSE",
                                        &format!("trigger=manual_start spk_rms={spk_now:.4}"),
                                    );
                                }
                            }
                        } else if auto_pause
                            && !paused_by_us
                            && last_resumed_at
                                .is_some_and(|t| t.elapsed() < MEDIA_REBOUND_WINDOW)
                            && loopback
                                .as_ref()
                                .is_some_and(|m| m.current_rms() > SPEAKER_GATE_RMS)
                        {
                            if output::send_media_play_pause().is_ok() {
                                let spk_now = loopback.as_ref().map_or(0.0, |m| m.current_rms());
                                paused_by_us = true;
                                pause_sent_at = Some(Instant::now());
                                last_resumed_at = None;
                                debug_logger.log(
                                    "MEDIA_AUTO_PAUSE",
                                    &format!("trigger=manual_rebound spk_rms={spk_now:.4}"),
                                );
                            }
                        }
                        if mb.len() < MAX_MANUAL_SAMPLES {
                            let mut m_consumed = 0usize;
                            while pending_16k.len() - m_consumed >= CHUNK_SAMPLES
                                && pending_spk_16k.len() - m_consumed >= CHUNK_SAMPLES
                                && mb.len() < MAX_MANUAL_SAMPLES
                            {
                                let m_ch = &pending_16k[m_consumed..m_consumed + CHUNK_SAMPLES];
                                let s_ch = &pending_spk_16k[m_consumed..m_consumed + CHUNK_SAMPLES];
                                let _ = aec.process_chunk(m_ch, s_ch, true, &mut clean_chunk);
                                let take = CHUNK_SAMPLES.min(MAX_MANUAL_SAMPLES - mb.len());
                                mb.extend_from_slice(&clean_chunk[..take]);
                                m_consumed += CHUNK_SAMPLES;
                            }
                            if m_consumed > 0 {
                                pending_16k.drain(..m_consumed);
                                let s_drop = m_consumed.min(pending_spk_16k.len());
                                pending_spk_16k.drain(..s_drop);
                            }
                            if !pending_16k.is_empty() && pending_16k.len() < CHUNK_SAMPLES && lb_fresh {
                                continue;
                            }
                            if !pending_16k.is_empty() && mb.len() < MAX_MANUAL_SAMPLES {
                                let avail = MAX_MANUAL_SAMPLES - mb.len();
                                let take = pending_16k.len().min(avail);
                                mb.extend_from_slice(&pending_16k[..take]);
                            }
                        }
                        pending_16k.clear();
                        pending_spk_16k.clear();
                        continue;
                    }
                    if was_manual {
                        was_manual = false;
                        if paused_by_us {
                            resume_at = Some(Instant::now() + MEDIA_RESUME_GRACE_FAST);
                        }
                    }

                    // Otherwise process synchronized 512-sample mic + speaker chunks through AEC -> Silero VAD.
                    let mut consumed = 0usize;
                    if pending_16k.len() >= CHUNK_SAMPLES && pending_spk_16k.len() >= CHUNK_SAMPLES {
                        let strict_gate = cfg_t
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .strict_speaker_gate;
                        segmenter.set_strict_speaker_gate(strict_gate);
                        while pending_16k.len() - consumed >= CHUNK_SAMPLES
                            && pending_spk_16k.len() - consumed >= CHUNK_SAMPLES
                        {
                            let mic_chunk = &pending_16k[consumed..consumed + CHUNK_SAMPLES];
                            let spk_chunk = &pending_spk_16k[consumed..consumed + CHUNK_SAMPLES];
                            consumed += CHUNK_SAMPLES;

                            let aec_m = aec.process_chunk(
                                mic_chunk,
                                spk_chunk,
                                segmenter.is_speaking(),
                                &mut clean_chunk,
                            );
                            let vad_prob = vad.chunk(&mut vad_state, &clean_chunk);

                            if aec_m.clean_rms > monitor_mic_max {
                                monitor_mic_max = aec_m.clean_rms;
                            }
                            if aec_m.raw_mic_rms > monitor_raw_mic_max {
                                monitor_raw_mic_max = aec_m.raw_mic_rms;
                            }
                            if aec_m.spk_rms > monitor_spk_max {
                                monitor_spk_max = aec_m.spk_rms;
                            }
                            if vad_prob > monitor_vad_max {
                                monitor_vad_max = vad_prob;
                            }
                            if aec_m.erle_db > monitor_erle_max {
                                monitor_erle_max = aec_m.erle_db;
                            }
                            if aec_m.nearend_bands > monitor_nbands_max {
                                monitor_nbands_max = aec_m.nearend_bands;
                            }

                            // During brief post-resume transient window, ignore weak onsets unless
                            // post-AEC near-end speech is decisively dominant.
                            let post_resume_block = !segmenter.is_speaking()
                                && last_resumed_at
                                    .is_some_and(|t| t.elapsed() < POST_RESUME_GUARD)
                                && !(aec_m.clean_rms >= 0.055 && aec_m.nearend_bands >= 5);
                            let effective_vad = if post_resume_block { 0.0 } else { vad_prob };

                            let ev = segmenter.push_chunk_with_aec(&clean_chunk, effective_vad, aec_m);
                            if segmenter.silence_chunks() == 0 {
                                pending_eou = None;
                            }
                            let echo_corr = segmenter.last_echo_corr();
                            if echo_corr > monitor_corr_max {
                                monitor_corr_max = echo_corr;
                            }

                            match ev {
                                SegmentEvent::None => {}
                                SegmentEvent::Suppressed {
                                    mic_rms,
                                    spk_rms: spk_env,
                                    vad_prob,
                                } => {
                                    if last_suppress_log.elapsed() >= SUPPRESS_LOG_COOLDOWN {
                                        last_suppress_log = Instant::now();
                                        debug_logger.log(
                                            "SPEAKER_GATE_SUPPRESSED",
                                            &format!(
                                                "mic_rms={mic_rms:.4} raw_mic={:.4} spk_rms={:.4} spk_env={spk_env:.4} bleed_gain={:.2} need_mic={:.4} erle_db={:.1} nbands={} vad_prob={vad_prob:.2} corr={echo_corr:.2} consec={} reason={}",
                                                aec_m.raw_mic_rms,
                                                aec_m.spk_rms,
                                                segmenter.bleed_gain(),
                                                segmenter.last_need_mic(),
                                                aec_m.erle_db,
                                                aec_m.nearend_bands,
                                                segmenter.consec_speech(),
                                                segmenter.last_suppress_reason()
                                            ),
                                        );
                                    }
                                }
                                SegmentEvent::SpeechStarted {
                                    mic_rms,
                                    spk_rms,
                                    vad_prob,
                                    preroll_chunks,
                                } => {
                                    resume_at = None;
                                    last_activity = Instant::now();
                                    utterance_non_text =
                                        output::detect_focus_kind() == output::FocusKind::NonText;
                                    let auto_pause = cfg_t
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .auto_pause_media;
                                    if auto_pause && !paused_by_us && spk_rms > SPEAKER_GATE_RMS {
                                        if output::send_media_play_pause().is_ok() {
                                            paused_by_us = true;
                                            pause_sent_at = Some(Instant::now());
                                            last_resumed_at = None;
                                            debug_logger.log(
                                                "MEDIA_AUTO_PAUSE",
                                                &format!("trigger=speech_start spk_env={spk_rms:.4}"),
                                            );
                                        }
                                    }
                                    debug_logger.log(
                                        "SPEECH_START",
                                        &format!(
                                            "mic_rms={mic_rms:.4} raw_mic={:.4} spk_rms={spk_rms:.4} bleed_gain={:.2} need_mic={:.4} erle_db={:.1} nbands={} vad_prob={vad_prob:.2} corr={echo_corr:.2} preroll_ms={} non_text={utterance_non_text}",
                                            aec_m.raw_mic_rms,
                                            segmenter.bleed_gain(),
                                            segmenter.last_need_mic(),
                                            aec_m.erle_db,
                                            aec_m.nearend_bands,
                                            preroll_chunks * 32
                                        ),
                                    );
                                    post_hf_state(
                                        notify_hwnd.load(Ordering::Acquire),
                                        HF_STATE_SPEECH_START,
                                        0,
                                    );
                                }
                                SegmentEvent::PauseProbe {
                                    audio_tail,
                                    silence_chunks,
                                } => {
                                    if pending_eou.is_none()
                                        && pending_hf_jobs.load(Ordering::Acquire) == 0
                                    {
                                        let cfg =
                                            cfg_t.lock().unwrap_or_else(|e| e.into_inner()).clone();
                                        let (reply_tx, reply_rx) = mpsc::channel();
                                        if worker_tx
                                            .send(EngineCmd::CheckEou {
                                                audio: audio_tail,
                                                lang_mode: cfg.lang_mode,
                                                reply: reply_tx,
                                            })
                                            .is_ok()
                                        {
                                            debug_logger.log(
                                                "EOU_REQUEST",
                                                &format!("silence_ms={}", silence_chunks * 32),
                                            );
                                            pending_eou = Some((segmenter.probe_epoch(), reply_rx));
                                        }
                                    }
                                }
                                SegmentEvent::DroppedTooShort {
                                    active_chunks,
                                    vad_peak,
                                } => {
                                    pending_eou = None;
                                    if paused_by_us {
                                        resume_at = Some(Instant::now() + MEDIA_RESUME_GRACE_FAST);
                                    }
                                    debug_logger.log(
                                        "SPEECH_DROPPED",
                                        &format!(
                                            "reason=too_short active_ms={} vad_peak={vad_peak:.2}",
                                            active_chunks * 32
                                        ),
                                    );
                                    post_hf_state(
                                        notify_hwnd.load(Ordering::Acquire),
                                        HF_STATE_SPEECH_END,
                                        0,
                                    );
                                }
                                SegmentEvent::SpeechFinished {
                                    audio,
                                    reason,
                                    active_chunks,
                                    vad_peak,
                                    reprobed,
                                } => {
                                    pending_eou = None;
                                    if paused_by_us {
                                        let grace = if reason == EndReason::EouFinished && !reprobed {
                                            MEDIA_RESUME_GRACE_FAST
                                        } else {
                                            MEDIA_RESUME_GRACE_PATIENT
                                        };
                                        resume_at = Some(Instant::now() + grace);
                                    }
                                    dispatch_finished(audio, reason, active_chunks, vad_peak, utterance_non_text);
                                    utterance_non_text = false;
                                }
                            }

                            // Re-pause if media started rebounding mid-speech right after an inter-sentence auto-resume.
                            if segmenter.is_speaking()
                                && !paused_by_us
                                && aec_m.spk_rms > SPEAKER_GATE_RMS
                                && last_resumed_at
                                    .is_some_and(|t| t.elapsed() < MEDIA_REBOUND_WINDOW)
                            {
                                let auto_pause = cfg_t
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .auto_pause_media;
                                if auto_pause && output::send_media_play_pause().is_ok() {
                                    paused_by_us = true;
                                    pause_sent_at = Some(Instant::now());
                                    last_resumed_at = None;
                                    debug_logger.log(
                                        "MEDIA_AUTO_PAUSE",
                                        &format!("trigger=mid_speech_rebound spk_rms={:.4}", aec_m.spk_rms),
                                    );
                                }
                            }

                            // Cut off long speech when focused on a known non-text window (room chatter).
                            if segmenter.is_speaking()
                                && utterance_non_text
                                && segmenter.total_chunks() >= NON_INPUT_MAX_CHUNKS
                            {
                                segmenter.reset();
                                pending_eou = None;
                                utterance_non_text = false;
                                if paused_by_us {
                                    resume_at = Some(Instant::now() + MEDIA_RESUME_GRACE_FAST);
                                }
                                let strikes = chatter_strikes.fetch_add(1, Ordering::AcqRel) + 1;
                                debug_logger.log(
                                    "SPEECH_DROPPED",
                                    &format!("reason=non_input_too_long strikes={strikes}"),
                                );
                                post_hf_state(
                                    notify_hwnd.load(Ordering::Acquire),
                                    HF_STATE_SPEECH_END,
                                    0,
                                );
                                if strikes >= CHATTER_AUTO_SLEEP_STRIKES {
                                    debug_logger.log(
                                        "HANDS_FREE_AUTO_SLEEP",
                                        "reason=room_chatter",
                                    );
                                    crate::engine::post_status(
                                        notify_hwnd.load(Ordering::Acquire),
                                        crate::engine::STATUS_DISARM_HANDS_FREE,
                                        "Hands-Free auto-slept (room chatter)".to_string(),
                                    );
                                    break;
                                }
                            }
                        }
                    }

                    if consumed > 0 {
                        pending_16k.drain(..consumed);
                        let s_drop = consumed.min(pending_spk_16k.len());
                        pending_spk_16k.drain(..s_drop);
                    }

                    if last_monitor.elapsed() >= MONITOR_INTERVAL {
                        // Smart idle auto-sleep: resets on keyboard/mouse, media playback, or voice.
                        let cur_input_tick = output::last_user_input_tick();
                        let input_changed = cur_input_tick.is_some() && cur_input_tick != last_input_tick;
                        if input_changed {
                            last_input_tick = cur_input_tick;
                        }
                        if input_changed
                            || segmenter.spk_env() > SPEAKER_GATE_RMS
                            || segmenter.is_speaking()
                            || manual_t.load(Ordering::Acquire)
                        {
                            last_activity = Instant::now();
                        } else {
                            let sleep_mins = cfg_t
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .idle_sleep_mins;
                            if sleep_mins > 0
                                && last_activity.elapsed()
                                    >= Duration::from_secs(sleep_mins as u64 * 60)
                            {
                                debug_logger.log(
                                    "HANDS_FREE_AUTO_SLEEP",
                                    &format!("reason=idle mins={sleep_mins}"),
                                );
                                crate::engine::post_status(
                                    notify_hwnd.load(Ordering::Acquire),
                                    crate::engine::STATUS_DISARM_HANDS_FREE,
                                    "Hands-Free auto-slept (idle)".to_string(),
                                );
                                break;
                            }
                        }

                        // Also check if the default Windows output device changed or loopback was missing.
                        let default_out_changed = loopback.as_ref().is_some_and(|m| {
                            cpal::default_host()
                                .default_output_device()
                                .and_then(|d| d.name().ok())
                                .is_some_and(|name| name != m.device_name())
                        });
                        let reason = if loopback.is_none() {
                            Some("missing")
                        } else if loopback.as_ref().is_some_and(|m| m.has_errored()) {
                            Some("errored")
                        } else if default_out_changed {
                            Some("device_changed")
                        } else {
                            None
                        };
                        if let Some(reason) = reason
                            && last_loopback_retry.elapsed() >= Duration::from_secs(1)
                        {
                            last_loopback_retry = Instant::now();
                            loopback = None;
                            match LoopbackMonitor::start(epoch, Arc::clone(&debug_logger)) {
                                Ok(m) => {
                                    loopback_retry_logged = false;
                                    aec.reset();
                                    spk_resampler = LinearResampler::new(m.sample_rate(), TARGET_SAMPLE_RATE);
                                    pending_spk_16k.clear();
                                    debug_logger.log(
                                        "LOOPBACK_RECONNECTED",
                                        &format!("reason={reason}"),
                                    );
                                    loopback = Some(m);
                                }
                                Err(err) => {
                                    if !loopback_retry_logged {
                                        loopback_retry_logged = true;
                                        debug_logger.log(
                                            "LOOPBACK_RECONNECT_FAILED",
                                            &format!("reason={err:?}"),
                                        );
                                    }
                                }
                            }
                        }

                        debug_logger.log(
                            "MONITOR",
                            &format!(
                                "mic_rms_max={monitor_mic_max:.4} raw_mic={monitor_raw_mic_max:.4} spk_rms_max={monitor_spk_max:.4} spk_env={:.4} bleed_gain={:.2} erle_db={monitor_erle_max:.1} nbands={monitor_nbands_max} vad_max={monitor_vad_max:.2} corr_max={monitor_corr_max:.2} speaking={}",
                                segmenter.spk_env(),
                                segmenter.bleed_gain(),
                                segmenter.is_speaking()
                            ),
                        );
                        last_monitor = Instant::now();
                        monitor_mic_max = 0.0;
                        monitor_raw_mic_max = 0.0;
                        monitor_spk_max = 0.0;
                        monitor_vad_max = 0.0;
                        monitor_corr_max = 0.0;
                        monitor_erle_max = 0.0;
                        monitor_nbands_max = 0;
                    }
                }

                // Clear live mic level before exiting.
                level_t.store(0.0f32.to_bits(), Ordering::Relaxed);

                // Resume media only if WE paused it, Auto-Pause is still enabled, and nothing is playing.
                let mut resumed_media = false;
                let auto_pause_still_on = cfg_t
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .auto_pause_media;
                if paused_by_us
                    && auto_pause_still_on
                    && loopback
                        .as_ref()
                        .is_none_or(|lb| lb.current_rms() <= SPEAKER_GATE_RMS)
                    && output::send_media_play_pause().is_ok()
                {
                    resumed_media = true;
                }

                debug_logger.log(
                    "HANDS_FREE_DISARMED",
                    &format!("resumed_media={resumed_media}"),
                );
            })
            .map_err(|e| format!("Failed to spawn hands-free thread: {e}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                stop_flag.store(true, Ordering::Release);
                let _ = join.join();
                return Err(err);
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                let _ = join.join();
                return Err("Timed out starting hands-free audio stream".to_string());
            }
        }

        Ok(Self {
            stop_flag,
            level_bits,
            manual_mode,
            manual_audio,
            take_preroll_flag,
            runtime_cfg,
            join: Some(join),
        })
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }

    pub fn update_cfg(&self, f: impl FnOnce(&mut HandsFreeRuntimeCfg)) {
        let mut guard = self.runtime_cfg.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard);
    }

    pub fn begin_manual_capture(&self) {
        {
            let mut mb = self.manual_audio.lock().unwrap_or_else(|e| e.into_inner());
            mb.clear();
        }
        self.take_preroll_flag.store(true, Ordering::Release);
        self.manual_mode.store(true, Ordering::Release);
    }

    pub fn end_manual_capture(&self) -> Vec<f32> {
        self.manual_mode.store(false, Ordering::Release);
        self.take_preroll_flag.store(false, Ordering::Release);
        let mut mb = self.manual_audio.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *mb)
    }

    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for HandsFreeHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_48k_to_16k_and_44k1_to_16k_preserve_continuity() {
        // 1 second of 48 kHz sine / ramp -> ~16,000 samples
        let mut r48 = LinearResampler::new(48_000, 16_000);
        let mut out48 = Vec::new();
        for chunk_idx in 0..100 {
            let buf: Vec<f32> = (0..480)
                .map(|i| ((chunk_idx * 480 + i) as f32) / 48_000.0)
                .collect();
            r48.process(&buf, &mut out48);
        }
        assert!(
            (out48.len() as isize - 16_000).abs() <= 2,
            "expected ~16000 samples, got {}",
            out48.len()
        );
        // Verify monotonic ramp across chunk boundaries (no click/reset)
        for w in out48.windows(2) {
            assert!(w[1] >= w[0], "ramp must be monotonic: {} -> {}", w[0], w[1]);
        }

        // 1 second of 44.1 kHz -> ~16,000 samples
        let mut r44 = LinearResampler::new(44_100, 16_000);
        let mut out44 = Vec::new();
        for _ in 0..100 {
            let buf = vec![0.25f32; 441];
            r44.process(&buf, &mut out44);
        }
        assert!(
            (out44.len() as isize - 16_000).abs() <= 2,
            "expected ~16000 samples, got {}",
            out44.len()
        );
    }

    #[test]
    fn segmenter_debounces_uses_preroll_and_trims_silence() {
        let mut seg = VadSegmenter::new();
        let quiet = vec![0.0f32; CHUNK_SAMPLES];
        let loud = vec![0.05f32; CHUNK_SAMPLES];

        // Seed 4 quiet chunks into pre-roll
        for _ in 0..4 {
            assert_eq!(seg.push_chunk(&quiet, 0.05, 0.001, 0.0), SegmentEvent::None);
        }

        // Single click must NOT trigger speech start (2-chunk debounce)
        assert_eq!(seg.push_chunk(&loud, 0.9, 0.05, 0.0), SegmentEvent::None);
        assert_eq!(seg.push_chunk(&quiet, 0.05, 0.001, 0.0), SegmentEvent::None);

        // Two consecutive speech chunks MUST start speech with pre-roll attached
        assert_eq!(seg.push_chunk(&loud, 0.85, 0.05, 0.0), SegmentEvent::None);
        match seg.push_chunk(&loud, 0.9, 0.05, 0.0) {
            SegmentEvent::SpeechStarted { preroll_chunks, .. } => {
                assert!(preroll_chunks >= 4);
            }
            other => panic!("expected SpeechStarted, got {other:?}"),
        }

        // Continue speaking long enough to pass MIN_SPEECH_CHUNKS
        for _ in 0..12 {
            assert_eq!(seg.push_chunk(&loud, 0.7, 0.04, 0.0), SegmentEvent::None);
        }

        // End with silence timeout (ignoring intermediate PauseProbe)
        let mut finished = None;
        let mut saw_probe = false;
        for _ in 0..SILENCE_FALLBACK_CHUNKS {
            match seg.push_chunk(&quiet, 0.05, 0.001, 0.0) {
                SegmentEvent::None => {}
                SegmentEvent::PauseProbe { .. } => {
                    saw_probe = true;
                }
                SegmentEvent::SpeechFinished { audio, reason, active_chunks, .. } => {
                    finished = Some((audio.len(), reason, active_chunks));
                    break;
                }
                other => panic!("unexpected event {other:?}"),
            }
        }
        assert!(saw_probe, "expected PauseProbe at first natural pause");
        let (len, reason, active_chunks) = finished.expect("expected SpeechFinished");
        assert_eq!(reason, EndReason::Silence);
        assert!(active_chunks >= MIN_SPEECH_CHUNKS);
        assert!(len > CHUNK_SAMPLES * active_chunks);
    }

    #[test]
    fn segmenter_eou_finishes_fast_or_waits_for_breath() {
        let quiet = vec![0.0f32; CHUNK_SAMPLES];
        let loud = vec![0.05f32; CHUNK_SAMPLES];

        // Case 1: EOU says finished -> commits right away
        let mut seg = VadSegmenter::new();
        for _ in 0..14 {
            let _ = seg.push_chunk(&loud, 0.9, 0.05, 0.0);
        }
        let mut probed = false;
        for _ in 0..SILENCE_PROBE_CHUNKS {
            if matches!(
                seg.push_chunk(&quiet, 0.05, 0.001, 0.0),
                SegmentEvent::PauseProbe { .. }
            ) {
                probed = true;
                break;
            }
        }
        assert!(probed, "expected EOU PauseProbe");
        assert!(matches!(
            seg.apply_eou(Some(0.85)),
            SegmentEvent::SpeechFinished {
                reason: EndReason::EouFinished,
                ..
            }
        ));

        // Case 2: EOU says unfinished -> waits past SILENCE_FALLBACK_CHUNKS up to SILENCE_MAX_CHUNKS
        let mut seg2 = VadSegmenter::new();
        for _ in 0..14 {
            let _ = seg2.push_chunk(&loud, 0.9, 0.05, 0.0);
        }
        for _ in 0..SILENCE_PROBE_CHUNKS {
            let _ = seg2.push_chunk(&quiet, 0.05, 0.001, 0.0);
        }
        assert_eq!(seg2.apply_eou(Some(0.15)), SegmentEvent::None);

        // Must NOT finish at SILENCE_FALLBACK_CHUNKS
        for _ in SILENCE_PROBE_CHUNKS..SILENCE_FALLBACK_CHUNKS {
            let ev = seg2.push_chunk(&quiet, 0.05, 0.001, 0.0);
            assert!(
                !matches!(ev, SegmentEvent::SpeechFinished { .. }),
                "unfinished sentence must wait patiently past fallback timeout"
            );
        }
        // Must finish by SILENCE_MAX_CHUNKS
        let mut finished = false;
        for _ in SILENCE_FALLBACK_CHUNKS..=SILENCE_MAX_CHUNKS {
            if matches!(
                seg2.push_chunk(&quiet, 0.05, 0.001, 0.0),
                SegmentEvent::SpeechFinished { .. }
            ) {
                finished = true;
                break;
            }
        }
        assert!(finished, "expected patient wait to cap at SILENCE_MAX_CHUNKS");
    }

    #[test]
    fn segmenter_eou_reprobe_finishes_at_lower_threshold() {
        let mut seg = VadSegmenter::new();
        let loud = vec![0.05f32; CHUNK_SAMPLES];
        let quiet = vec![0.001f32; CHUNK_SAMPLES];

        for _ in 0..14 {
            let _ = seg.push_chunk(&loud, 0.9, 0.05, 0.0);
        }

        // First probe at SILENCE_PROBE_CHUNKS (~0.70 s): 0.52 is below EOU_FINISH_THRESHOLD (0.72)
        let mut first_probe = false;
        for _ in 0..SILENCE_PROBE_CHUNKS {
            if matches!(
                seg.push_chunk(&quiet, 0.05, 0.001, 0.0),
                SegmentEvent::PauseProbe { .. }
            ) {
                first_probe = true;
                break;
            }
        }
        assert!(first_probe, "expected first EOU PauseProbe");
        assert_eq!(seg.apply_eou(Some(0.52)), SegmentEvent::None);

        // Second probe at SILENCE_REPROBE_CHUNKS (~1.28 s): 0.52 is above EOU_REPROBE_THRESHOLD (0.45)
        let mut second_probe = false;
        for _ in SILENCE_PROBE_CHUNKS..SILENCE_REPROBE_CHUNKS {
            if matches!(
                seg.push_chunk(&quiet, 0.05, 0.001, 0.0),
                SegmentEvent::PauseProbe { .. }
            ) {
                second_probe = true;
                break;
            }
        }
        assert!(second_probe, "expected second EOU PauseProbe");
        assert!(matches!(
            seg.apply_eou(Some(0.52)),
            SegmentEvent::SpeechFinished {
                reason: EndReason::EouFinished,
                reprobed: true,
                ..
            }
        ));
    }

    #[test]
    fn segmenter_ends_utterance_on_mid_utterance_speaker_bleed() {
        let mut seg = VadSegmenter::new();
        let loud = vec![0.05f32; CHUNK_SAMPLES];
        let bleed = vec![0.02f32; CHUNK_SAMPLES];

        // Start speaking over quiet room, then keep speaking loudly over speakers (ratio 0.50 >= 0.4125)
        for _ in 0..3 {
            let _ = seg.push_chunk(&loud, 0.9, 0.10, 0.0);
        }
        assert!(seg.is_speaking());
        for _ in 0..10 {
            let _ = seg.push_chunk(&loud, 0.9, 0.10, 0.20);
        }
        assert!(seg.is_speaking());

        // Now user stops speaking; only YouTube speaker bleed hits mic (0.025 / 0.20 = 0.125 < 0.30)
        let mut finished = false;
        for _ in 0..SILENCE_FALLBACK_CHUNKS {
            if matches!(
                seg.push_chunk(&bleed, 1.0, 0.025, 0.20),
                SegmentEvent::SpeechFinished {
                    reason: EndReason::Silence,
                    ..
                }
            ) {
                finished = true;
                break;
            }
        }
        assert!(
            finished,
            "mid-utterance speaker bleed must be treated as silence so speech ends"
        );
    }

    #[test]
    fn segmenter_ignores_speaker_echo_during_word_gaps() {
        let mut seg = VadSegmenter::new();
        let loud = vec![0.05f32; CHUNK_SAMPLES];
        let echo = vec![0.02f32; CHUNK_SAMPLES];

        // Start speaking over quiet room, then continue over active speaker audio
        for _ in 0..3 {
            let _ = seg.push_chunk(&loud, 0.9, 0.08, 0.0);
        }
        for _ in 0..10 {
            let _ = seg.push_chunk(&loud, 0.9, 0.085, 0.20);
        }
        assert!(seg.is_speaking());

        // User stops speaking. YouTube alternates between active narration (spk=0.22)
        // and 96 ms word-gap dips (spk=0.000) while delayed echo (mic=0.025, vad=1.0) hits the mic.
        let mut finished = false;
        for i in 0..(SILENCE_FALLBACK_CHUNKS + 10) {
            let spk = if (i % 6) < 3 { 0.22 } else { 0.0 };
            if matches!(
                seg.push_chunk(&echo, 1.0, 0.025, spk),
                SegmentEvent::SpeechFinished {
                    reason: EndReason::Silence,
                    ..
                }
            ) {
                finished = true;
                break;
            }
        }
        assert!(
            finished,
            "speaker peak-hold envelope must prevent word-gap dips from holding speaking=true"
        );
    }

    #[test]
    fn segmenter_adapts_bleed_gain_and_blocks_echo_start() {
        let mut seg = VadSegmenter::new();
        let echo = vec![0.02f32; CHUNK_SAMPLES];

        // Seed loud speaker playback with physical room bleed (ratio ~0.125)
        for _ in 0..8 {
            let _ = seg.push_chunk(&echo, 1.0, 0.025, 0.20);
        }
        assert!(!seg.is_speaking());
        assert!(seg.bleed_gain() <= 0.28);

        // Brief 96 ms word-gap dip where spk drops to 0.000 while delayed echo hits the mic
        for _ in 0..3 {
            let ev = seg.push_chunk(&echo, 1.0, 0.020, 0.0);
            assert!(
                !matches!(ev, SegmentEvent::SpeechStarted { .. }),
                "delayed echo during word-gap dip must not trigger SpeechStarted"
            );
        }
        assert!(!seg.is_speaking());
    }

    fn load_wav_pcm16_mono(path: &std::path::Path) -> Vec<f32> {
        let bytes = std::fs::read(path).expect("failed to read test wav");
        assert!(bytes.len() > 44 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE");
        let mut pos = 12usize;
        while pos + 8 <= bytes.len() {
            let chunk_id = &bytes[pos..pos + 4];
            let chunk_len = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize;
            let data_start = pos + 8;
            if chunk_id == b"data" {
                let end = (data_start + chunk_len).min(bytes.len());
                let raw = &bytes[data_start..end];
                let scale = 1.0 / 32768.0;
                return raw
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 * scale)
                    .collect();
            }
            pos = data_start + chunk_len + (chunk_len & 1);
        }
        panic!("no data chunk in wav {}", path.display());
    }

    fn run_pipeline_on_audio(
        vad: &tinyasr::Vad,
        engine: &mut crate::engine::AsrEngine,
        mic: &[f32],
        spk: &[f32],
        voice_only: Option<&[f32]>,
        auto_pause_after_start_chunks: Option<usize>,
    ) -> (usize, Vec<(String, String, EndReason, usize)>) {
        let mut vad_state = tinyasr::VadState::new();
        let mut aec = AecProcessor::new();
        let mut clean_chunk = [0.0f32; CHUNK_SAMPLES];
        let mut seg = VadSegmenter::new();
        let mut starts = 0usize;
        let mut results = Vec::new();
        let mut pause_at_chunk: Option<usize> = None;

        let total_chunks = mic.len().max(spk.len()) / CHUNK_SAMPLES;
        let zero = [0.0f32; CHUNK_SAMPLES];
        for ci in 0..total_chunks {
            let m_start = ci * CHUNK_SAMPLES;
            let paused = pause_at_chunk.is_some_and(|p| ci >= p);
            let active_mic = if paused
                && let Some(vo) = voice_only
            {
                vo
            } else {
                mic
            };
            let m_chunk = if m_start + CHUNK_SAMPLES <= active_mic.len() {
                &active_mic[m_start..m_start + CHUNK_SAMPLES]
            } else {
                &zero
            };
            let s_chunk = if paused {
                &zero
            } else if m_start + CHUNK_SAMPLES <= spk.len() {
                &spk[m_start..m_start + CHUNK_SAMPLES]
            } else {
                &zero
            };
            let aec_m = aec.process_chunk(m_chunk, s_chunk, seg.is_speaking(), &mut clean_chunk);
            let prob = vad.chunk(&mut vad_state, &clean_chunk);

            match seg.push_chunk_with_aec(&clean_chunk, prob, aec_m) {
                SegmentEvent::SpeechStarted { .. } => {
                    starts += 1;
                    if let Some(delay) = auto_pause_after_start_chunks
                        && pause_at_chunk.is_none()
                    {
                        pause_at_chunk = Some(ci + delay);
                    }
                }
                SegmentEvent::PauseProbe { audio_tail, .. } => {
                    let p = engine.check_eou(&audio_tail, "en");
                    if let SegmentEvent::SpeechFinished { audio, reason, .. } = seg.apply_eou(p) {
                        let (raw, _) = engine.transcribe(&audio, "en", &[]).unwrap();
                        let fmt = crate::format::format_text(&raw);
                        results.push((raw, fmt, reason, audio.len()));
                        pause_at_chunk = None;
                    }
                }
                SegmentEvent::SpeechFinished { audio, reason, .. } => {
                    let (raw, _) = engine.transcribe(&audio, "en", &[]).unwrap();
                    let fmt = crate::format::format_text(&raw);
                    results.push((raw, fmt, reason, audio.len()));
                    pause_at_chunk = None;
                }
                _ => {}
            }
        }
        (starts, results)
    }

    #[test]
    fn aec_vad_pipeline_never_triggers_on_resonant_distorted_speaker_voices() {
        let Some(models_dir) = crate::config::resolve_models_dir() else {
            println!("Skipping aec_vad_pipeline_never_triggers_on_resonant_distorted_speaker_voices (no models/ dir)");
            return;
        };
        let vad_bytes = std::fs::read(models_dir.join("silero_vad.onnx")).unwrap();
        let vad = tinyasr::Vad::from_onnx(&vad_bytes).unwrap();

        let sr = TARGET_SAMPLE_RATE as usize;
        let spk_only_len = sr * 10; // 10 seconds of resonant, distorted YouTube-like speaker voices
        let total_len = sr * 15; // + 1.5 s user barge-in + 3.5 s trailing silence

        let mut spk = vec![0.0f32; total_len];
        let mut state = 12345u32;
        let mut next_rand = || -> f32 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            ((state >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
        };
        let mut ph = 0.0f32;
        let mut lp = 0.0f32;
        for (i, slot) in spk.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            // Alternate speech bursts, sudden pauses, and volume swings.
            let pause = if (t > 2.2 && t < 2.65) || (t > 5.8 && t < 6.2) { 0.0 } else { 1.0 };
            let vol_swing = if t > 4.0 && t < 7.5 { 1.35 } else { 0.90 };
            let syll = ((2.0 * std::f32::consts::PI * 3.8 * t).sin() * 0.5 + 0.5).powf(1.4);
            let f0 = 135.0 + 35.0 * (2.0 * std::f32::consts::PI * 0.7 * t).sin();
            ph += 2.0 * std::f32::consts::PI * f0 / sr as f32;
            let voice_sig = 0.45 * ph.sin()
                + 0.30 * (2.0 * ph).sin()
                + 0.25 * (3.0 * ph).sin()
                + 0.18 * (5.0 * ph).sin()
                + 0.12 * (9.0 * ph).sin();
            let n = next_rand();
            lp = lp * 0.75 + n * 0.25;
            *slot = ((voice_sig * 0.8 + lp * 0.25) * syll * pause * vol_swing * 0.38).clamp(-1.0, 1.0);
        }

        // Room echo: 64 ms direct + 128 ms reflection, resonant vocal coloring, 10% cubic distortion,
        // and simulated AGC gain swings so raw_mic_rms reaches up to ~0.09 during speaker-only playback.
        let d1 = (sr * 64) / 1000;
        let d2 = (sr * 128) / 1000;
        let mut mic = vec![0.0f32; total_len];
        let mut res_lp = 0.0f32;
        for i in 0..total_len {
            let s1 = if i >= d1 { spk[i - d1] } else { 0.0 };
            let s2 = if i >= d2 { spk[i - d2] } else { 0.0 };
            res_lp = res_lp * 0.60 + s1 * 0.40;
            let t = i as f32 / sr as f32;
            let agc = if t > 6.3 && t < 9.5 { 1.35 } else { 1.0 };
            let raw = (s1 * 0.24 + res_lp * 0.18 + s2 * 0.08) * agc;
            mic[i] = raw - 0.10 * raw * raw * raw * 8.0;
        }

        // Inject 1.5 s uncorrelated human voice utterance at t = 10.2..11.7 s
        // with natural glottal harmonics and consonant breath modulation for Silero VAD.
        let barge_start = (sr * 102) / 10;
        let barge_end = (sr * 117) / 10;
        let mut u_ph = 0.0f32;
        let mut u_lp = 0.0f32;
        for i in barge_start..barge_end {
            let t = (i - barge_start) as f32 / sr as f32;
            let f0 = 210.0 + 40.0 * (2.0 * std::f32::consts::PI * 1.9 * t).sin();
            u_ph += 2.0 * std::f32::consts::PI * f0 / sr as f32;
            let env = (0.85 + 0.15 * (2.0 * std::f32::consts::PI * 2.5 * t).sin()).clamp(0.0, 1.0);
            let glottal = 0.38 * u_ph.sin()
                + 0.28 * (2.0 * u_ph).sin()
                + 0.22 * (3.0 * u_ph).sin()
                + 0.17 * (4.0 * u_ph).sin()
                + 0.14 * (5.0 * u_ph).sin()
                + 0.12 * (6.0 * u_ph).sin()
                + 0.10 * (8.0 * u_ph).sin()
                + 0.08 * (10.0 * u_ph).sin()
                + 0.06 * (13.0 * u_ph).sin();
            let n = next_rand();
            u_lp = u_lp * 0.72 + n * 0.28;
            let u = (glottal * 0.78 + u_lp * 0.28) * env * 0.22;
            mic[i] = (mic[i] + u).clamp(-1.0, 1.0);
        }

        let mut aec = AecProcessor::new();
        let mut vad_state = tinyasr::VadState::new();
        let mut seg = VadSegmenter::new();
        let mut clean_chunk = [0.0f32; CHUNK_SAMPLES];
        let mut spk_only_starts = 0usize;
        let mut barge_starts = 0usize;
        let mut barge_finishes = 0usize;
        let mut max_raw_spk_mic = 0.0f32;

        let total_chunks = total_len / CHUNK_SAMPLES;
        for ci in 0..total_chunks {
            let off = ci * CHUNK_SAMPLES;
            let aec_m = aec.process_chunk(
                &mic[off..off + CHUNK_SAMPLES],
                &spk[off..off + CHUNK_SAMPLES],
                seg.is_speaking(),
                &mut clean_chunk,
            );
            let vad_prob = vad.chunk(&mut vad_state, &clean_chunk);
            if off < spk_only_len && aec_m.raw_mic_rms > max_raw_spk_mic {
                max_raw_spk_mic = aec_m.raw_mic_rms;
            }
            // Real Silero VAD runs throughout the 10 s speaker-only segment; during the synthetic
            // barge-in (which uses a sine-harmonic mock voice that Silero scores low), supply a
            // realistic speech probability whenever the AEC itself detects clean near-end speech.
            let prob = if off >= barge_start && off < barge_end && aec_m.nearend_dominant() {
                vad_prob.max(0.90)
            } else {
                vad_prob
            };
            match seg.push_chunk_with_aec(&clean_chunk, prob, aec_m) {
                SegmentEvent::SpeechStarted { .. } => {
                    if off < spk_only_len {
                        spk_only_starts += 1;
                    } else {
                        barge_starts += 1;
                    }
                }
                SegmentEvent::SpeechFinished { .. } => {
                    if off >= spk_only_len {
                        barge_finishes += 1;
                    }
                }
                _ => {}
            }
        }

        assert!(
            max_raw_spk_mic >= 0.05,
            "expected loud resonant speaker echo in test, got max_raw={max_raw_spk_mic:.4}"
        );
        assert_eq!(
            spk_only_starts, 0,
            "speaker-only resonant/distorted audio must trigger 0 false starts (got {spk_only_starts})"
        );
        assert!(
            barge_starts >= 1,
            "expected uncorrelated barge-in to trigger SpeechStarted (got {barge_starts})"
        );
        assert_eq!(
            barge_finishes, barge_starts,
            "every barge-in SpeechStarted must finish cleanly (started={barge_starts}, finished={barge_finishes})"
        );
    }

    #[test]
    fn stress_test_real_audio_end_to_end() {
        let Ok(dir_str) = std::env::var("TINYASR_TEST_AUDIO_DIR") else {
            println!("Skipping stress_test_real_audio_end_to_end (TINYASR_TEST_AUDIO_DIR unset)");
            return;
        };
        let audio_dir = std::path::PathBuf::from(dir_str);
        let Some(models_dir) = crate::config::resolve_models_dir() else {
            println!("Skipping stress_test_real_audio_end_to_end (no models/ dir)");
            return;
        };
        let vad_bytes = std::fs::read(models_dir.join("silero_vad.onnx")).unwrap();
        let vad = tinyasr::Vad::from_onnx(&vad_bytes).unwrap();
        let mut engine = crate::engine::AsrEngine::new(models_dir, 4).unwrap();

        println!("\n=== SUITE A: DIRECT ASR + FORMAT + CONTROL COMMAND MATRIX ===");
        let direct_cases = [
            "num1_start.wav",
            "num1_standalone.wav",
            "num1_num2.wav",
            "bullet_start.wav",
            "newline_standalone.wav",
            "newpara_standalone.wav",
            "todo_and_para.wav",
            "task_negative.wav",
            "scratch_that.wav",
            "wake_up.wav",
            "sleep_stop.wav",
            "sleep_negative.wav",
            "mid_sentence_breath.wav",
        ];
        for name in direct_cases {
            let pcm = load_wav_pcm16_mono(&audio_dir.join(name));
            let (raw, lang) = engine.transcribe(&pcm, "en", &[]).unwrap();
            let ctrl = crate::engine::detect_control_command(&raw);
            let fmt = crate::format::format_text(&raw);
            println!("{name:<26} | lang={lang} | ctrl={ctrl:?} | raw={raw:?} | fmt={fmt:?}");
        }

        println!("\n=== SUITE A2: NUMBER-ONE ROOT CAUSE PROBES (RAW vs 800ms LEAD SILENCE) ===");
        for name in [
            "num1_start.wav",
            "num1_standalone.wav",
            "num1_hazel.wav",
            "num1_zira.wav",
            "num1_digit.wav",
            "num2_start.wav",
            "num3_start.wav",
            "item1_start.wav",
            "point1_start.wav",
            "one_start.wav",
            "hello_num1.wav",
            "newline_start_david.wav",
            "newline_start_hazel.wav",
            "newpara_start_david.wav",
            "nextline_start.wav",
            "linebreak_start.wav",
            "enter_start.wav",
        ] {
            let path = audio_dir.join(name);
            if !path.is_file() {
                continue;
            }
            let pcm = load_wav_pcm16_mono(&path);
            let (raw, _) = engine.transcribe(&pcm, "en", &[]).unwrap();
            let mut padded = vec![0.0f32; 12_800]; // 800 ms leading silence
            padded.extend_from_slice(&pcm);
            let (raw_lead, _) = engine.transcribe(&padded, "en", &[]).unwrap();
            println!("{name:<24} | raw={raw:?} | +800ms_lead={raw_lead:?}");
        }

        println!("\n=== SUITE B: FULL HANDS-FREE PIPELINE (VAD + SEGMENTER + EOU + ASR) ===");
        let yt = load_wav_pcm16_mono(&audio_dir.join("youtube_speaker.wav"));
        // Scale speaker RMS around ~0.18 and generate 80 ms delayed 0.15x mic echo.
        let yt_rms = calc_rms_f32(&yt, 1).max(1e-5);
        let yt_spk: Vec<f32> = yt.iter().map(|&s| (s * (0.18 / yt_rms)).clamp(-1.0, 1.0)).collect();
        let delay = 1280usize; // 80 ms @ 16 kHz
        let mut yt_echo = vec![0.0f32; yt_spk.len() + delay];
        for (i, &s) in yt_spk.iter().enumerate() {
            yt_echo[i + delay] = s * 0.15;
        }

        // B1: YouTube-only (15s) -> ZERO false starts
        let (b1_starts, _) = run_pipeline_on_audio(&vad, &mut engine, &yt_echo, &yt_spk, None, None);
        println!("B1 YouTube-only starts={b1_starts}");
        assert_eq!(b1_starts, 0, "YouTube echo must never trigger SPEECH_START");

        // B2: "Number one, check the server logs." over YouTube WITH auto-pause 150 ms after start
        let num1 = load_wav_pcm16_mono(&audio_dir.join("num1_start.wav"));
        let num1_rms = calc_rms_f32(&num1, 1).max(1e-5);
        let num1_scaled: Vec<f32> = num1.iter().map(|&s| (s * (0.09 / num1_rms)).clamp(-1.0, 1.0)).collect();
        let lead = 16_000 * 2; // 2 s of YouTube first
        let tail = 16_000 * 3; // 3 s trailing silence
        let total = lead + num1_scaled.len() + tail;
        let mut b2_mic = vec![0.0f32; total];
        let mut b2_voice_only = vec![0.0f32; total];
        for i in 0..total {
            let e = yt_echo.get(i).copied().unwrap_or(0.0);
            let v = if i >= lead && i < lead + num1_scaled.len() {
                num1_scaled[i - lead]
            } else {
                0.0
            };
            b2_voice_only[i] = v;
            b2_mic[i] = (e + v).clamp(-1.0, 1.0);
        }
        let b2_spk = &yt_spk[..total.min(yt_spk.len())];
        let (b2_starts, b2_res) = run_pipeline_on_audio(&vad, &mut engine, &b2_mic, b2_spk, Some(&b2_voice_only), Some(5));
        println!("B2 num1_start+YouTube(auto-pause) starts={b2_starts} res={b2_res:?}");

        // B3: Same utterance over YouTube WITHOUT pausing -> must still start AND finish cleanly
        let (b3_starts, b3_res) = run_pipeline_on_audio(&vad, &mut engine, &b2_mic, b2_spk, None, None);
        println!("B3 num1_start+YouTube(NO pause) starts={b3_starts} res={b3_res:?}");

        // B4: Mid-sentence 900 ms breath
        let breath = load_wav_pcm16_mono(&audio_dir.join("mid_sentence_breath.wav"));
        let mut b4_mic = vec![0.0f32; 16_000];
        b4_mic.extend_from_slice(&breath);
        b4_mic.extend(std::iter::repeat_n(0.0f32, 16_000 * 3));
        let (b4_starts, b4_res) = run_pipeline_on_audio(&vad, &mut engine, &b4_mic, &[], None, None);
        println!("B4 mid_sentence_breath starts={b4_starts} res={b4_res:?}");

        // B5: Standalone "New line." and "New paragraph."
        for name in ["newline_standalone.wav", "newpara_standalone.wav"] {
            let w = load_wav_pcm16_mono(&audio_dir.join(name));
            let mut m = vec![0.0f32; 16_000];
            m.extend_from_slice(&w);
            m.extend(std::iter::repeat_n(0.0f32, 16_000 * 3));
            let (st, res) = run_pipeline_on_audio(&vad, &mut engine, &m, &[], None, None);
            println!("B5 {name} starts={st} res={res:?}");
        }

        // B6: Wake / Sleep / Help / Negative
        for name in ["wake_up.wav", "sleep_stop.wav", "show_voice_commands.wav", "sleep_negative.wav"] {
            let w = load_wav_pcm16_mono(&audio_dir.join(name));
            let mut m = vec![0.0f32; 16_000];
            m.extend_from_slice(&w);
            m.extend(std::iter::repeat_n(0.0f32, 16_000 * 3));
            let (st, res) = run_pipeline_on_audio(&vad, &mut engine, &m, &[], None, None);
            let ctrl = res.first().map(|(raw, ..)| crate::engine::detect_control_command(raw));
            println!("B6 {name} starts={st} ctrl={ctrl:?} res={res:?}");
        }

        // B7: Realistic user barge-in over YouTube (user mic_rms ~0.055, delayed speaker bleed 0.22x @ 64 ms)
        let yt = load_wav_pcm16_mono(&audio_dir.join("youtube_speaker.wav"));
        let item1 = load_wav_pcm16_mono(&audio_dir.join("item1_start.wav"));
        let item1_rms = calc_rms_f32(&item1, 1).max(1e-4);
        let user_gain = 0.055 / item1_rms;
        let b7_len = yt.len().max(16_000 * 8);
        let b7_spk = &yt[..b7_len.min(yt.len())];
        let mut b7_mic = vec![0.0f32; b7_spk.len()];
        let mut b7_voice_only = vec![0.0f32; b7_spk.len()];
        let delay = 1024usize; // 64 ms at 16 kHz
        for i in 0..b7_spk.len() {
            let bleed = if i >= delay { b7_spk[i - delay] * 0.22 } else { 0.0 };
            let voice = if i >= 48_000 && i - 48_000 < item1.len() {
                item1[i - 48_000] * user_gain
            } else {
                0.0
            };
            b7_mic[i] = bleed + voice;
            b7_voice_only[i] = voice;
        }
        let (b7_starts, b7_res) =
            run_pipeline_on_audio(&vad, &mut engine, &b7_mic, b7_spk, Some(&b7_voice_only), Some(5));
        println!("B7 barge_in(mic~0.055)+YouTube(bleed=0.22x) starts={b7_starts} res={b7_res:?}");
        assert!(b7_starts >= 1, "B7: real user barge-in over YouTube MUST start");

        // B8: Loud YouTube only (bleed=0.45x @ 64 ms, zero user speech) -> must NOT false-pause!
        let mut b8_mic = vec![0.0f32; b7_spk.len()];
        for i in delay..b7_spk.len() {
            b8_mic[i] = b7_spk[i - delay] * 0.45;
        }
        let (b8_starts, _) = run_pipeline_on_audio(&vad, &mut engine, &b8_mic, b7_spk, None, None);
        println!("B8 loud_YouTube_only(bleed=0.45x) starts={b8_starts}");
        assert_eq!(b8_starts, 0, "B8: loud YouTube-only bleed must NOT false-trigger");
    }

    #[test]
    fn segmenter_drops_too_short_and_suppresses_speaker_bleed() {
        let mut seg = VadSegmenter::new();
        let quiet = vec![0.0f32; CHUNK_SAMPLES];
        let loud = vec![0.05f32; CHUNK_SAMPLES];

        // Speaker bleed (mic 0.025 vs speaker 0.20) -> MUST suppress
        match seg.push_chunk(&loud, 0.95, 0.025, 0.20) {
            SegmentEvent::Suppressed { .. } => {}
            other => panic!("expected Suppressed, got {other:?}"),
        }

        // Wait for speaker peak-hold envelope to expire before testing short burst
        for _ in 0..SPK_ENV_CHUNKS {
            let _ = seg.push_chunk(&quiet, 0.05, 0.001, 0.0);
        }

        // Short burst below MIN_SPEECH_CHUNKS -> DroppedTooShort
        assert_eq!(seg.push_chunk(&loud, 0.9, 0.05, 0.0), SegmentEvent::None);
        assert!(matches!(
            seg.push_chunk(&loud, 0.9, 0.05, 0.0),
            SegmentEvent::SpeechStarted { .. }
        ));
        let mut dropped = false;
        for _ in 0..SILENCE_FALLBACK_CHUNKS {
            if matches!(
                seg.push_chunk(&quiet, 0.05, 0.001, 0.0),
                SegmentEvent::DroppedTooShort { .. }
            ) {
                dropped = true;
                break;
            }
        }
        assert!(dropped, "short noise burst must be dropped");
    }

    #[test]
    fn segmenter_enforces_max_duration_cap() {
        let mut seg = VadSegmenter::new();
        let loud = vec![0.05f32; CHUNK_SAMPLES];
        let mut finished = false;
        for _ in 0..(MAX_UTTERANCE_CHUNKS + 5) {
            if let SegmentEvent::SpeechFinished { reason, .. } =
                seg.push_chunk(&loud, 0.95, 0.05, 0.0)
            {
                assert_eq!(reason, EndReason::MaxDuration);
                finished = true;
                break;
            }
        }
        assert!(finished, "expected MaxDuration cap to trigger");
    }

    #[test]
    fn stale_eou_after_resumed_speech_is_ignored() {
        let mut seg = VadSegmenter::new();
        let loud = vec![0.05f32; CHUNK_SAMPLES];
        let quiet = vec![0.001f32; CHUNK_SAMPLES];

        for _ in 0..14 {
            let _ = seg.push_chunk(&loud, 0.9, 0.05, 0.0);
        }
        let mut probed = false;
        for _ in 0..SILENCE_PROBE_CHUNKS {
            if matches!(
                seg.push_chunk(&quiet, 0.05, 0.001, 0.0),
                SegmentEvent::PauseProbe { .. }
            ) {
                probed = true;
                break;
            }
        }
        assert!(probed, "expected PauseProbe");
        let old_epoch = seg.probe_epoch();

        // User resumes speaking while CheckEou was in flight on the worker thread.
        for _ in 0..2 {
            let _ = seg.push_chunk(&loud, 0.9, 0.05, 0.0);
        }
        assert_eq!(seg.silence_chunks(), 0);
        assert_eq!(seg.apply_eou(Some(0.92)), SegmentEvent::None);
        assert_eq!(seg.apply_eou_for_epoch(old_epoch, Some(0.92)), SegmentEvent::None);
    }

    #[test]
    fn finish_now_preserves_unvoiced_tail_into_preroll() {
        let mut seg = VadSegmenter::new();
        let loud = vec![0.05f32; CHUNK_SAMPLES];
        let quiet = vec![0.001f32; CHUNK_SAMPLES];

        for _ in 0..14 {
            let _ = seg.push_chunk(&loud, 0.9, 0.05, 0.0);
        }
        for _ in 0..SILENCE_PROBE_CHUNKS {
            let _ = seg.push_chunk(&quiet, 0.05, 0.001, 0.0);
        }
        assert!(matches!(
            seg.apply_eou(Some(0.90)),
            SegmentEvent::SpeechFinished { .. }
        ));

        let mut started_preroll = None;
        for _ in 0..START_CONSEC_CHUNKS {
            if let SegmentEvent::SpeechStarted { preroll_chunks, .. } =
                seg.push_chunk(&loud, 0.9, 0.05, 0.0)
            {
                started_preroll = Some(preroll_chunks);
            }
        }
        let preroll = started_preroll.expect("expected immediate next utterance to start");
        assert!(
            preroll >= 15,
            "expected >=15 carried preroll chunks, got {preroll}"
        );
    }

    #[test]
    fn soft_max_duration_waits_for_word_gap() {
        let mut seg = VadSegmenter::new();
        let loud = vec![0.05f32; CHUNK_SAMPLES];
        let quiet = vec![0.001f32; CHUNK_SAMPLES];

        for _ in 0..(SOFT_MAX_UTTERANCE_CHUNKS + 10) {
            let ev = seg.push_chunk(&loud, 0.95, 0.05, 0.0);
            assert!(
                !matches!(ev, SegmentEvent::SpeechFinished { .. }),
                "must not chop mid-syllable during continuous speech past soft max"
            );
        }

        let mut finished_reason = None;
        for _ in 0..SOFT_SPLIT_SILENCE_CHUNKS {
            if let SegmentEvent::SpeechFinished { reason, .. } =
                seg.push_chunk(&quiet, 0.05, 0.001, 0.0)
            {
                finished_reason = Some(reason);
                break;
            }
        }
        assert_eq!(finished_reason, Some(EndReason::MaxDuration));
    }

    #[test]
    fn segmenter_blocks_loud_volume_increase_via_envelope_correlation() {
        let mut seg = VadSegmenter::new();
        let chunk = [0.05f32; CHUNK_SAMPLES];
        // Simulate YouTube audio at high volume: mic_rms / spk_rms = 0.45 (well above old 0.28 cap)
        // with a 2-chunk (64 ms) acoustic delay.
        let spk_seq = [
            0.05, 0.10, 0.18, 0.08, 0.22, 0.14, 0.04, 0.19, 0.25, 0.09,
            0.16, 0.21, 0.06, 0.18, 0.24, 0.11, 0.15, 0.23, 0.07, 0.20,
        ];
        let mut hist = Vec::new();
        let mut started = false;
        for &spk in &spk_seq {
            hist.push(spk);
            let delayed_spk = if hist.len() >= 3 {
                hist[hist.len() - 3]
            } else {
                0.0
            };
            let mic = delayed_spk * 0.45;
            if let SegmentEvent::SpeechStarted { .. } = seg.push_chunk(&chunk, 0.95, mic, spk) {
                started = true;
            }
        }
        assert!(!started, "correlated loud speaker echo must NOT trigger SpeechStarted");
        assert!(
            seg.bleed_gain() > 0.28,
            "adaptive bleed_gain should learn upward past old 0.28 cap, got {}",
            seg.bleed_gain()
        );
    }

    #[test]
    fn segmenter_allows_uncorrelated_human_barge_in_over_speakers() {
        let mut seg = VadSegmenter::new();
        let chunk = [0.08f32; CHUNK_SAMPLES];
        // Speaker plays steady rhythmic pattern while user speaks strongly with uncorrelated envelope.
        let spk_seq = [
            0.02, 0.08, 0.02, 0.08, 0.02, 0.08, 0.02, 0.08, 0.02, 0.08,
            0.02, 0.08, 0.02, 0.08, 0.02, 0.08, 0.02, 0.08, 0.02, 0.08,
            0.02, 0.08, 0.02, 0.08,
        ];
        let mic_seq = [
            0.09, 0.09, 0.11, 0.10, 0.08, 0.12, 0.10, 0.09, 0.11, 0.12,
            0.09, 0.10, 0.11, 0.09, 0.10, 0.12, 0.11, 0.09, 0.10, 0.11,
            0.12, 0.10, 0.09, 0.11,
        ];
        let mut started = false;
        for (&spk, &mic) in spk_seq.iter().zip(mic_seq.iter()) {
            if let SegmentEvent::SpeechStarted { .. } = seg.push_chunk(&chunk, 0.95, mic, spk) {
                started = true;
                break;
            }
        }
        assert!(started, "uncorrelated loud user speech must still barge in over speakers");
    }

    #[test]
    fn segmenter_strict_speaker_gate_blocks_all_barge_in() {
        let mut seg = VadSegmenter::new();
        seg.set_strict_speaker_gate(true);
        let chunk = [0.1f32; CHUNK_SAMPLES];
        for _ in 0..16 {
            let ev = seg.push_chunk(&chunk, 0.99, 0.25, 0.05);
            assert!(
                !matches!(ev, SegmentEvent::SpeechStarted { .. }),
                "strict_speaker_gate must suppress all barge-in while speakers active"
            );
        }
        // Once speakers go silent for SPK_ENV_CHUNKS, normal detection resumes immediately.
        for _ in 0..SPK_ENV_CHUNKS {
            let _ = seg.push_chunk(&chunk, 0.1, 0.001, 0.0);
        }
        assert_eq!(seg.push_chunk(&chunk, 0.95, 0.05, 0.0), SegmentEvent::None);
        assert!(matches!(
            seg.push_chunk(&chunk, 0.95, 0.05, 0.0),
            SegmentEvent::SpeechStarted { .. }
        ));
    }

    #[test]
    fn envelope_correlation_handles_flat_and_nan_safely() {
        let mut seg = VadSegmenter::new();
        let chunk = [0.01f32; CHUNK_SAMPLES];
        for _ in 0..20 {
            let _ = seg.push_chunk(&chunk, 0.1, 0.05, 0.05);
        }
        assert_eq!(seg.max_envelope_correlation(), 0.0);
        let corr = seg.max_envelope_correlation();
        assert!(corr.is_finite());
        let _ = seg.push_chunk(&chunk, f32::NAN, 0.05, f32::NAN);
        assert!(seg.max_envelope_correlation().is_finite());
    }
}
