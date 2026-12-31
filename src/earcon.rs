//! Zero-disk, lazily synthesized in-memory WAV earcon chimes (~14 KiB total when first played).
//!
//! Buffers live inside a `'static` `OnceLock` so `PlaySoundW(SND_MEMORY | SND_ASYNC)` never
//! reads freed memory.

use std::f32::consts::PI;
use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

const SAMPLE_RATE: u32 = 16_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EarconKind {
    Success,
    Confirm,
    Error,
}

struct EarconBank {
    success: Box<[u8]>,
    confirm: Box<[u8]>,
    error: Box<[u8]>,
}

static BANK: OnceLock<EarconBank> = OnceLock::new();

struct NoteSpec {
    freq_hz: f32,
    duration_ms: f32,
    tau_ms: f32,
    peak_amp: f32,
}

fn build_wav(notes: &[NoteSpec]) -> Box<[u8]> {
    let mut pcm: Vec<i16> = Vec::new();
    for n in notes {
        let count = ((SAMPLE_RATE as f32 * n.duration_ms) / 1000.0).round() as usize;
        if count == 0 {
            continue;
        }
        let attack = ((SAMPLE_RATE as f32 * 0.006) as usize).clamp(1, (count / 3).max(1));
        let release = ((SAMPLE_RATE as f32 * 0.008) as usize).clamp(1, (count / 3).max(1));
        let tau_s = (n.tau_ms * 0.001).max(0.001);
        for i in 0..count {
            let sample = if n.freq_hz <= 0.0 {
                0.0
            } else {
                let env_in = if i < attack {
                    0.5 * (1.0 - (PI * i as f32 / attack as f32).cos())
                } else {
                    1.0
                };
                let env_out = if i + release >= count {
                    let rem = count.saturating_sub(i + 1);
                    0.5 * (1.0 - (PI * rem as f32 / release as f32).cos())
                } else {
                    1.0
                };
                let t = i as f32 / SAMPLE_RATE as f32;
                let decay = (-t / tau_s).exp();
                let overtone_decay = (-2.5 * t / tau_s).exp();
                let tone = (2.0 * PI * n.freq_hz * t).sin()
                    + 0.06 * overtone_decay * (4.0 * PI * n.freq_hz * t).sin();
                (tone * env_in * env_out * decay * n.peak_amp).clamp(-1.0, 1.0)
            };
            pcm.push((sample * i16::MAX as f32).round() as i16);
        }
    }

    let data_bytes = (pcm.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in pcm {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav.into_boxed_slice()
}

fn bank() -> &'static EarconBank {
    BANK.get_or_init(|| EarconBank {
        // Warm upward fifth felt-mallet tap (D4 -> A4)
        success: build_wav(&[
            NoteSpec { freq_hz: 293.66, duration_ms: 48.0, tau_ms: 22.0, peak_amp: 0.070 },
            NoteSpec { freq_hz: 440.00, duration_ms: 86.0, tau_ms: 34.0, peak_amp: 0.078 },
        ]),
        // Gentle rising minor-third inflection (E4 -> G4, no repeated alarm beep)
        confirm: build_wav(&[
            NoteSpec { freq_hz: 329.63, duration_ms: 52.0, tau_ms: 24.0, peak_amp: 0.074 },
            NoteSpec { freq_hz: 0.0,    duration_ms: 14.0, tau_ms: 10.0, peak_amp: 0.0 },
            NoteSpec { freq_hz: 392.00, duration_ms: 92.0, tau_ms: 36.0, peak_amp: 0.080 },
        ]),
        // Soft muted low wooden thud (B3 -> F#3)
        error: build_wav(&[
            NoteSpec { freq_hz: 246.94, duration_ms: 54.0, tau_ms: 24.0, peak_amp: 0.078 },
            NoteSpec { freq_hz: 185.00, duration_ms: 88.0, tau_ms: 34.0, peak_amp: 0.078 },
        ]),
    })
}

pub fn play_earcon(kind: EarconKind, enabled: bool) {
    if !enabled {
        return;
    }
    let b = bank();
    let wav: &'static [u8] = match kind {
        EarconKind::Success => &b.success,
        EarconKind::Confirm => &b.confirm,
        EarconKind::Error => &b.error,
    };
    unsafe {
        PlaySoundW(
            wav.as_ptr() as *const u16,
            ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_click_free_wav_buffers() {
        let b = bank();
        let max_subtle = i16::MAX as i32 / 8;
        for wav in [&b.success, &b.confirm, &b.error] {
            assert!(wav.len() > 44);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[36..40], b"data");
            let data_len = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
            assert_eq!(data_len + 44, wav.len());
            let first = i16::from_le_bytes([wav[44], wav[45]]);
            let last = i16::from_le_bytes([wav[wav.len() - 2], wav[wav.len() - 1]]);
            assert_eq!(first, 0);
            assert_eq!(last, 0);
            let peak = wav[44..]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs() as i32)
                .max()
                .unwrap_or(0);
            assert!(peak > 0, "earcon must not be silent");
            assert!(peak < max_subtle, "earcon peak {peak} exceeds subtle cap {max_subtle}");
        }
    }
}
