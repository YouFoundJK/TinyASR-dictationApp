use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

pub struct Recorder {
    stream: Option<Stream>,
    samples: Arc<Mutex<Vec<f32>>>,
    level_bits: Arc<AtomicU32>,
    sample_rate: u32,
}

impl Recorder {
    pub fn start() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "No default microphone found".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("Failed to query microphone config: {e}"))?;

        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate.0;
        let channels = config.channels.max(1) as usize;

        // Pre-allocate ~10 seconds of mono audio so recording avoids early reallocations.
        let samples = Arc::new(Mutex::new(Vec::with_capacity(sample_rate as usize * 10)));
        let level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let buf = Arc::clone(&samples);
        let lvl = Arc::clone(&level_bits);

        let err_fn = |err| {
            eprintln!("Audio input stream error: {err}");
        };

        let stream = match sample_format {
            SampleFormat::F32 => device.build_input_stream(
                &config,
                move |data: &[f32], _| push_mono_f32(&buf, &lvl, data, channels),
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_input_stream(
                &config,
                move |data: &[i16], _| push_mono_i16(&buf, &lvl, data, channels),
                err_fn,
                None,
            ),
            SampleFormat::U16 => device.build_input_stream(
                &config,
                move |data: &[u16], _| push_mono_u16(&buf, &lvl, data, channels),
                err_fn,
                None,
            ),
            other => return Err(format!("Unsupported microphone sample format: {other:?}")),
        }
        .map_err(|e| format!("Failed to open microphone stream: {e}"))?;

        stream
            .play()
            .map_err(|e| format!("Failed to start microphone stream: {e}"))?;

        Ok(Self {
            stream: Some(stream),
            samples,
            level_bits,
            sample_rate,
        })
    }

    /// Returns the most recent normalized microphone level in `[0.0, 1.0]`.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }

    pub fn stop(mut self) -> Vec<f32> {
        // Drop the stream first so the microphone and WASAPI capture thread stop immediately.
        drop(self.stream.take());
        self.level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);

        let raw = {
            let mut guard = self.samples.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };

        if self.sample_rate == TARGET_SAMPLE_RATE || raw.is_empty() {
            raw
        } else {
            resample_linear(&raw, self.sample_rate, TARGET_SAMPLE_RATE)
        }
    }
}

/// Maps mono RMS amplitude through a gentle noise gate and perceptual curve to `[0.0, 1.0]`.
pub(crate) fn compute_level(rms: f32) -> f32 {
    const NOISE_GATE: f32 = 0.004;
    if !rms.is_finite() || rms < NOISE_GATE {
        0.0
    } else {
        ((rms - NOISE_GATE) * 16.0).sqrt().clamp(0.0, 1.0)
    }
}

fn store_level(lvl: &AtomicU32, sum_sq: f32, count: usize) {
    let rms = if count > 0 {
        (sum_sq / count as f32).sqrt()
    } else {
        0.0
    };
    lvl.store(compute_level(rms).to_bits(), Ordering::Relaxed);
}

fn push_mono_f32(dst: &Arc<Mutex<Vec<f32>>>, lvl: &AtomicU32, data: &[f32], channels: usize) {
    let mut out = dst.lock().unwrap_or_else(|e| e.into_inner());
    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if channels == 1 {
        for &s in data {
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    } else {
        let inv = 1.0 / channels as f32;
        for frame in data.chunks_exact(channels) {
            let s = frame.iter().copied().sum::<f32>() * inv;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    }
    store_level(lvl, sum_sq, count);
}

fn push_mono_i16(dst: &Arc<Mutex<Vec<f32>>>, lvl: &AtomicU32, data: &[i16], channels: usize) {
    let mut out = dst.lock().unwrap_or_else(|e| e.into_inner());
    let scale = 1.0 / (i16::MAX as f32 + 1.0);
    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if channels == 1 {
        for &raw in data {
            let s = raw as f32 * scale;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    } else {
        let inv = scale / channels as f32;
        for frame in data.chunks_exact(channels) {
            let s = frame.iter().map(|&r| r as f32).sum::<f32>() * inv;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    }
    store_level(lvl, sum_sq, count);
}

fn push_mono_u16(dst: &Arc<Mutex<Vec<f32>>>, lvl: &AtomicU32, data: &[u16], channels: usize) {
    let mut out = dst.lock().unwrap_or_else(|e| e.into_inner());
    let scale = 1.0 / 32768.0;
    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if channels == 1 {
        for &raw in data {
            let s = (raw as f32 - 32768.0) * scale;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    } else {
        let inv = scale / channels as f32;
        for frame in data.chunks_exact(channels) {
            let s = frame.iter().map(|&r| r as f32 - 32768.0).sum::<f32>() * inv;
            out.push(s);
            sum_sq += s * s;
            count += 1;
        }
    }
    store_level(lvl, sum_sq, count);
}

fn resample_linear(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if input.len() < 2 || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((input.len() as f64) / ratio).round() as usize;
    let mut out = Vec::with_capacity(out_len);
    let last = input.len() - 1;

    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos as usize;
        if idx >= last {
            out.push(input[last]);
        } else {
            let frac = (pos - idx as f64) as f32;
            let a = input[idx];
            let b = input[idx + 1];
            out.push(a + (b - a) * frac);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_mapping_gates_silence_and_scales_speech() {
        assert_eq!(compute_level(0.0), 0.0);
        assert_eq!(compute_level(0.001), 0.0);
        assert_eq!(compute_level(0.0039), 0.0);
        let speech = compute_level(0.05);
        assert!(speech > 0.5 && speech <= 1.0, "expected >0.5 for speech, got {speech}");
        assert_eq!(compute_level(1.0), 1.0);
    }
}
