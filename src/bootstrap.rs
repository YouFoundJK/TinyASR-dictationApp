use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::read::GzDecoder;

use crate::config::discover_model_packs;

const HF_MODELS_BASE: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn dir_has_any_model_hint(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower == "silero_vad.onnx"
            || lower == "silero_vad.onnx.gz"
            || lower == "tinylid.bin"
            || lower == "tinylid.bin.gz"
            || lower.ends_with(".tzf")
            || lower.ends_with(".tzf.gz")
        {
            return true;
        }
    }
    false
}

/// Find an existing `models` folder containing any TinyASR files (including `.gz`),
/// or return `<exe_dir>\models` (creating it if needed).
pub fn ensure_models_dir() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            if let Some(dir) = cur {
                candidates.push(dir.join("models"));
                cur = dir.parent();
            } else {
                break;
            }
        }
    }
    candidates.push(PathBuf::from("models"));
    candidates.push(PathBuf::from("../../models"));
    candidates.push(PathBuf::from("../../../models"));

    if let Some(found) = candidates.into_iter().find(|p| dir_has_any_model_hint(p)) {
        return found;
    }

    let default_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("models")))
        .unwrap_or_else(|| PathBuf::from("models"));
    let _ = fs::create_dir_all(&default_dir);
    default_dir
}

pub fn decompress_gz_file(gz_path: &Path, dst_path: &Path) -> Result<(), String> {
    let tmp_path = dst_path.with_extension(format!(
        "{}.tmp",
        dst_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin")
    ));

    let in_file = File::open(gz_path)
        .map_err(|e| format!("Failed to open {}: {e}", gz_path.display()))?;
    let mut decoder = GzDecoder::new(BufReader::new(in_file));

    let out_file = File::create(&tmp_path)
        .map_err(|e| format!("Failed to create {}: {e}", tmp_path.display()))?;
    let mut writer = BufWriter::new(out_file);

    if let Err(e) = io::copy(&mut decoder, &mut writer) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to decompress {}: {e}", gz_path.display()));
    }
    drop(writer);

    fs::rename(&tmp_path, dst_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!(
            "Failed to move {} to {}: {e}",
            tmp_path.display(),
            dst_path.display()
        )
    })
}

fn decompress_pending_gz(models_dir: &Path) -> Result<(), String> {
    let Ok(entries) = fs::read_dir(models_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let is_model_gz = lower.ends_with(".tzf.gz")
            || lower == "silero_vad.onnx.gz"
            || lower == "tinylid.bin.gz";
        if !is_model_gz {
            continue;
        }
        let unzipped_name = &name[..name.len() - 3];
        let dst = models_dir.join(unzipped_name);
        if !dst.is_file() {
            decompress_gz_file(&path, &dst)?;
        }
        let _ = fs::remove_file(&path);
    }
    Ok(())
}

fn download_and_unzip(models_dir: &Path, remote_name: &str, local_name: &str) -> Result<(), String> {
    let url = format!("{HF_MODELS_BASE}/{remote_name}");
    let tmp_gz = models_dir.join(format!("{remote_name}.download"));
    let dst = models_dir.join(local_name);

    let status = Command::new("curl.exe")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&tmp_gz)
        .arg(&url)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("Failed to run curl.exe to download {remote_name}: {e}"))?;

    if !status.success() {
        let _ = fs::remove_file(&tmp_gz);
        return Err(format!(
            "Failed to download {remote_name} from Hugging Face ({url}). Check your internet connection."
        ));
    }

    let res = decompress_gz_file(&tmp_gz, &dst);
    let _ = fs::remove_file(&tmp_gz);
    res
}

/// Ensures `models_dir` is ready to run:
/// 1. Auto-decompresses any `.tzf.gz`, `silero_vad.onnx.gz`, or `tinylid.bin.gz` already in `models_dir`.
/// 2. Auto-downloads `silero_vad.onnx` if missing.
/// 3. Auto-downloads `en-ru-uk.tzf` (English) if no `.tzf` model is present.
/// 4. Auto-downloads `tinylid.bin` if multiple `.tzf` packs are present and it is missing.
pub fn bootstrap_models(models_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(models_dir)
        .map_err(|e| format!("Failed to create {}: {e}", models_dir.display()))?;

    decompress_pending_gz(models_dir)?;

    let vad_path = models_dir.join("silero_vad.onnx");
    if !vad_path.is_file() {
        download_and_unzip(models_dir, "silero_vad.onnx.gz", "silero_vad.onnx")?;
    }

    if discover_model_packs(models_dir).is_empty() {
        download_and_unzip(models_dir, "en-ru-uk.tzf.gz", "en-ru-uk.tzf")?;
    }

    let pack_count = discover_model_packs(models_dir).len();
    let lid_path = models_dir.join("tinylid.bin");
    if pack_count > 1 && !lid_path.is_file() {
        download_and_unzip(models_dir, "tinylid.bin.gz", "tinylid.bin")?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    #[test]
    fn decompress_gz_roundtrips() {
        let tmp_dir = std::env::temp_dir().join("tinyasr_dictate_gz_test");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let gz_path = tmp_dir.join("sample.tzf.gz");
        let dst_path = tmp_dir.join("sample.tzf");
        let payload = b"tinyasr-gzip-roundtrip-payload-1234567890";

        let f = File::create(&gz_path).unwrap();
        let mut enc = GzEncoder::new(f, Compression::default());
        enc.write_all(payload).unwrap();
        enc.finish().unwrap();

        decompress_gz_file(&gz_path, &dst_path).unwrap();
        assert_eq!(fs::read(&dst_path).unwrap(), payload);

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
