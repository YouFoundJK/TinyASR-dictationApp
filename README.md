# TinyASR Dictate

An ultra-lightweight, native 64-bit Windows (`x86_64`) dictation app powered by Telegram's **TinyASR**.

Ships configured for **English** out of the box, with dynamic support for **all 75 TinyASR languages** — no Electron, no webview, no cloud, and **0% idle CPU**.

## Highlights

- **Tiny binary:** `1.34 MiB` (`tinyasr-dictate.exe`, native 64-bit `x86_64`)
- **Low RAM (~60–69 MiB total active):** Keeps **only 1 ASR model pack loaded at a time**, freeing the previous model before loading the next. Optional `tinylid.bin` (~4.2 MiB) enables automatic spoken-language detection when you install multiple packs.
- **0% idle CPU:** Microphone stream (`cpal` / WASAPI) is only opened while recording; the worker thread sleeps on a channel when idle.
- **Custom global hotkey:** Pick any keyboard key via the Settings dialog (`WH_KEYBOARD_LL` hook).
- **Talk modes:** **Hold to Talk** or **Press to Toggle** (default hotkey: `F8`).
- **Dynamic languages:** Automatically discovers every `*.tzf` pack placed in `models\`. Works with English alone (`en-ru-uk.tzf`) or any combination of TinyASR's 75 languages.
- **Output modes:**
  - **Auto-Paste (Clipboard)** — saves and restores your clipboard (most reliable for Unicode scripts).
  - **Direct Type (`SendInput`)** — types directly via `KEYEVENTF_UNICODE` without touching the clipboard.
  - **Copy to Clipboard Only** — leaves the transcript on the clipboard for manual pasting.
- **Minimal native UI:** System tray icon (teal = ready, red = recording, amber = transcribing), small native Settings dialog, and a click-through floating recording dot when active.

## Benchmarks & Resource Footprint

Measured with `cargo test --release -- --nocapture` (`verify_models_swap_and_ram`) on Windows x64 using a 1-second (`16,000` sample) 16 kHz silent audio clip across 3 separate model packs to verify single-model swapping:

- **Release Binary Size:** `1.34 MiB` (`1,401,344` bytes, stripped, thin LTO)
- **Idle CPU:** `0%` (microphone closed, worker thread blocked on channel)
- **RAM Note:** Every row below is the **total RAM for the entire process combined** (Rust app + Win32 UI + optional `tinylid` + `silero_vad` + active ASR model). Because the previous ASR pack is explicitly dropped (`self.loaded = None`) before loading the next one, **models are never stacked in RAM**.

| Stage | Load Time | 1s Silence Decode | Working Set (Total) | Private RAM (Total) |
| :--- | ---: | ---: | ---: | ---: |
| Baseline (idle, no models loaded) | — | — | 5.1 MiB | 0.8 MiB |
| After `tinylid.bin` + `silero_vad.onnx` | 38.6 ms | — | 13.6 MiB | 9.2 MiB |
| Active: `en-ru-uk.tzf` | 258.2 ms | 1.2 ms | 64.7 MiB | 60.7 MiB |
| Swap to `hi-mr-ur.tzf` | 257.4 ms | 1.5 ms | 69.1 MiB | 64.0 MiB |
| Swap to `ta-te-kn-ml.tzf` | 243.5 ms | 1.4 ms | 67.3 MiB | 62.4 MiB |
| Swap back to `en-ru-uk.tzf` | 172.3 ms | 1.4 ms | 65.0 MiB | 59.8 MiB |

### Peak RAM & Audio Length Scaling

- **Peak measured RAM (3-pack swap test):** **69.1 MiB** Working Set (**64.0 MiB** Private RAM).
- **Single English pack total:** **64.7 MiB** WS / **60.7 MiB** Private (~5 MiB app + ~8.5 MiB `tinylid`/VAD + ~51 MiB model; ~5 MiB lower without `tinylid.bin`).
- **Minimum audio length:** **150 ms** (`2,400` samples at 16 kHz) — shorter accidental taps are ignored.
- **Maximum audio length:** **No hard cap**. During recording, audio is buffered in mono `f32` (~11.5 MiB/min at 48 kHz native mic rate), resampled to 16 kHz (~3.8 MiB/min), and freed immediately after transcription. `tinyasr::Transcription` processes long audio in VAD-split chunks using ~2–3 MiB constant internal RAM, and `tinylid` inspects up to 30 s of speech.

## Quick Start (English)

1. Download the app from **GitHub Actions** or build from source.
2. Run the download script to fetch **English (`en-ru-uk.tzf`)** and **Silero VAD (`silero_vad.onnx`)** into `models\`:
   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1
   ```
3. Launch `tinyasr-dictate.exe`. It sits quietly in the system tray.
4. Default hotkey is **`F8`** (**Hold to Talk**). Right-click the tray icon and choose **Settings...** to change your hotkey, talk mode, language, or text output mode.

## Adding More Languages

TinyASR Dictate automatically discovers **any `.tzf` model pack** placed in the `models\` folder (from [TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models)). No recompilation needed!

### Option 1: Use the download script

Pass one or more pack names to `-Packs`. Adding multiple packs (or `-WithLid`) also downloads `tinylid.bin` (~4.2 MiB) so you can choose **Auto (detect)** in the tray menu or Settings:

```powershell
# Example: English + French/German + Japanese (with auto language detection)
powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1 -Packs en-ru-uk,fr-de,ja -WithLid

# Example: English + Hindi/Marathi/Urdu + Tamil/Telugu/Kannada/Malayalam
powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1 -Packs en-ru-uk,hi-mr-ur,ta-te-kn-ml -WithLid
```

### Option 2: Drop `.tzf` files manually

Download any `.tzf.gz` from `https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models`, decompress it to `models\<pack>.tzf`, and restart `tinyasr-dictate.exe`. Every language code in the filename (e.g., `fr-de.tzf` → `fr`, `de`) appears in the **Language** menu automatically.

### Optional: Limit auto-detection candidates

By default, **Auto (detect)** chooses among all languages found in `models\*.tzf`. If you want to restrict detection to a specific subset (for better accuracy with multilingual packs), set `lid_langs` in `tinyasr-dictate.cfg` next to the executable:

```ini
lang_mode=auto
lid_langs=en,de,fr
```

## Building with GitHub Actions (Manual)

To avoid using GitHub Actions free-tier minutes on every commit, the **Build Windows x64** workflow (`.github/workflows/build.yml`) runs **manually only**:

1. Open the repository's **Actions** tab on GitHub.
2. Select **Build Windows x64** → **Run workflow**.
3. Optionally enter a `release_tag` (e.g., `v0.1.0`) to publish a GitHub Release; leave it empty to just generate downloadable artifacts (`tinyasr-dictate.exe` and `tinyasr-dictate-win64.zip`).
4. Extract the zip, run `scripts\download_models.ps1`, and launch `tinyasr-dictate.exe`.

## Building from Source

On Windows with MSVC + Windows SDK (or MinGW-w64 via `rust-toolchain.toml`):

```powershell
cargo build --release
cargo test --release -- --nocapture
```

## License

TinyASR Dictate is licensed under the [MIT License](LICENSE).

- Vendored `tinyasr` (`vendor/tinyasr`) and the Telegram TinyASR model weights remain under the **Apache License 2.0** (see `vendor/tinyasr/LICENSE`).
- Silero VAD (`silero_vad.onnx`) is licensed under the **MIT License**.
