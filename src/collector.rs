//! Opt-in local training audio collector (`collect_audio=true` in `tinyjarvis.cfg`).
//!
//! Writes 16 kHz mono 16-bit PCM `.wav` clips + matching `.txt` transcripts into
//! `training_data\clips\` right next to `tinyjarvis.exe`, and appends a NeMo/Lhotse-compatible
//! JSONL record (with both raw ASR `text` and final TinyJarvis `formatted_text`) to
//! `training_data\manifest.jsonl`. Zero disk I/O and zero directories created when disabled.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::json_escape;
use crate::win_util::exe_sibling_path;

const SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;

static CLIP_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct ClipRecord<'a> {
    pub audio: &'a [f32],
    /// Raw text produced directly by the TinyASR model (before Smart Formatting).
    pub raw_text: &'a str,
    /// Final text produced by TinyJarvis (after Smart Formatting, or raw text for voice commands).
    pub formatted_text: &'a str,
    pub lang: &'a str,
    pub source: &'a str,
    /// `"dictation"` or `"command"`.
    pub kind: &'a str,
    pub infer_ms: u128,
    pub hotwords_count: usize,
    pub hotwords_score: f32,
}

pub fn training_data_dir() -> PathBuf {
    exe_sibling_path("training_data")
}

/// Saves a single 16 kHz mono f32 utterance + transcript to `training_data\` next to the exe.
pub fn record_clip(rec: &ClipRecord<'_>) -> Result<PathBuf, String> {
    record_clip_in(&training_data_dir(), rec)
}

/// Testable core: writes `clips/utt_<unix_ms>_<seq>.{wav,txt}` and appends to `manifest.jsonl`.
pub fn record_clip_in(base_dir: &Path, rec: &ClipRecord<'_>) -> Result<PathBuf, String> {
    if rec.audio.is_empty() {
        return Err("empty audio buffer".to_string());
    }

    let clips_dir = base_dir.join("clips");
    fs::create_dir_all(&clips_dir)
        .map_err(|e| format!("Failed to create {}: {e}", clips_dir.display()))?;

    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = format!("utt_{unix_ms}_{seq:04}");
    let wav_name = format!("{stem}.wav");
    let txt_name = format!("{stem}.txt");
    let wav_path = clips_dir.join(&wav_name);
    let txt_path = clips_dir.join(&txt_name);

    write_wav_pcm16(&wav_path, rec.audio, SAMPLE_RATE)?;

    let raw_trimmed = rec.raw_text.trim();
    let formatted_trimmed = rec.formatted_text.trim();
    let txt_body = if formatted_trimmed.is_empty() {
        raw_trimmed
    } else {
        formatted_trimmed
    };
    fs::write(&txt_path, format!("{txt_body}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", txt_path.display()))?;

    let duration_sec = rec.audio.len() as f64 / SAMPLE_RATE as f64;
    let rel_wav = format!("clips/{wav_name}");
    let rel_txt = format!("clips/{txt_name}");
    let active_score = if rec.hotwords_count > 0 {
        rec.hotwords_score
    } else {
        0.0
    };
    let line = format!(
        "{{\"audio_filepath\":\"{}\",\"transcript_filepath\":\"{}\",\"duration\":{:.3},\"lang\":\"{}\",\"source\":\"{}\",\"kind\":\"{}\",\"infer_ms\":{},\"hotwords_count\":{},\"hotwords_score\":{:.2},\"text\":\"{}\",\"formatted_text\":\"{}\"}}\n",
        json_escape(&rel_wav),
        json_escape(&rel_txt),
        duration_sec,
        json_escape(rec.lang),
        json_escape(rec.source),
        json_escape(rec.kind),
        rec.infer_ms,
        rec.hotwords_count,
        active_score,
        json_escape(raw_trimmed),
        json_escape(formatted_trimmed),
    );

    let manifest_path = base_dir.join("manifest.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&manifest_path)
        .map_err(|e| format!("Failed to open {}: {e}", manifest_path.display()))?;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("Failed to append {}: {e}", manifest_path.display()))?;

    Ok(wav_path)
}

fn write_wav_pcm16(path: &Path, audio: &[f32], sample_rate: u32) -> Result<(), String> {
    let data_bytes = (audio.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE / 8);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format = 1
    buf.extend_from_slice(&CHANNELS.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    for &s in audio {
        let clamped = if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let pcm = (clamped * 32767.0).round() as i16;
        buf.extend_from_slice(&pcm.to_le_bytes());
    }

    fs::write(path, &buf).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{JsonParser, JsonVal};

    #[test]
    fn writes_valid_wav_txt_and_manifest_jsonl() {
        let dir = std::env::temp_dir().join(format!(
            "tinyjarvis_collector_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let samples = vec![0.0f32, 0.5, -0.5, 1.5, -1.5, f32::NAN];
        let wav_path = record_clip_in(
            &dir,
            &ClipRecord {
                audio: &samples,
                raw_text: "um hello \"TinyASR\" bullet point test",
                formatted_text: "Hello \"TinyASR\"\n- Test",
                lang: "en",
                source: "manual",
                kind: "dictation",
                infer_ms: 42,
                hotwords_count: 5,
                hotwords_score: 1.5,
            },
        )
        .expect("record_clip_in should succeed");

        let wav = fs::read(&wav_path).expect("wav should exist");
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        let data_len = u32::from_le_bytes(wav[40..44].try_into().unwrap());
        assert_eq!(data_len as usize, samples.len() * 2);

        let txt_path = wav_path.with_extension("txt");
        let txt = fs::read_to_string(&txt_path).expect("sidecar txt should exist");
        assert_eq!(txt, "Hello \"TinyASR\"\n- Test\n");

        let manifest = fs::read_to_string(dir.join("manifest.jsonl")).expect("manifest should exist");
        let lines: Vec<&str> = manifest.lines().collect();
        assert_eq!(lines.len(), 1);
        let parsed = JsonParser::parse(lines[0]).expect("manifest line must be valid JSON");
        assert_eq!(
            parsed.get("text").and_then(JsonVal::as_str),
            Some("um hello \"TinyASR\" bullet point test")
        );
        assert_eq!(
            parsed.get("formatted_text").and_then(JsonVal::as_str),
            Some("Hello \"TinyASR\"\n- Test")
        );
        assert_eq!(parsed.get("lang").and_then(JsonVal::as_str), Some("en"));
        assert_eq!(parsed.get("source").and_then(JsonVal::as_str), Some("manual"));
        assert_eq!(parsed.get("kind").and_then(JsonVal::as_str), Some("dictation"));
        assert_eq!(parsed.get("infer_ms").and_then(JsonVal::as_f64), Some(42.0));
        assert_eq!(parsed.get("hotwords_count").and_then(JsonVal::as_f64), Some(5.0));
        assert!(
            parsed
                .get("audio_filepath")
                .and_then(JsonVal::as_str)
                .unwrap()
                .starts_with("clips/utt_")
        );
        assert!(
            parsed
                .get("transcript_filepath")
                .and_then(JsonVal::as_str)
                .unwrap()
                .ends_with(".txt")
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
