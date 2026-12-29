# TinyASR Dictate

An ultra-lightweight, native 64-bit Windows (`x86_64`) dictation app powered by Telegram's **TinyASR** for **English**, **Hindi**, and **Malayalam**.

No Electron, no webview, no cloud, and **0% idle CPU**.

## Highlights

- **Tiny binary:** `1.34 MiB` (`tinyasr-dictate.exe`, native 64-bit `x86_64`)
- **Low RAM (~60–69 MiB total active):** Uses `tinylid` (~4.2 MiB) + `silero_vad.onnx` (~2.1 MiB) and keeps **only 1 ASR model pack loaded at a time**, freeing the previous model before loading the next.
- **0% idle CPU:** Microphone stream (`cpal` / WASAPI) is only opened while recording; the worker thread sleeps on a channel when idle.
- **Custom global hotkey:** Pick any keyboard key via the Settings dialog (`WH_KEYBOARD_LL` hook).
- **Talk modes:** **Hold to Talk** or **Press to Toggle** (default hotkey: `F8`).
- **Languages:** **Auto (EN / HI / ML)** via `tinylid`, or lock manually to **English**, **Hindi**, or **Malayalam**.
- **Output modes:**
  - **Auto-Paste (Clipboard)** — saves and restores your clipboard (most reliable for Hindi & Malayalam Unicode).
  - **Direct Type (SendInput)** — types directly via `KEYEVENTF_UNICODE` without touching the clipboard.
  - **Copy to Clipboard Only** — leaves the transcript on the clipboard for manual pasting.
- **Minimal native UI:** System tray icon (teal = ready, red = recording, amber = transcribing), small native Settings dialog, and a click-through floating recording dot when active.

## Benchmarks & Resource Footprint

Measured with `cargo test --release -- --nocapture` (`verify_models_swap_and_ram`) on Windows x64 using a 1-second (`16,000` sample) 16 kHz silent audio clip:

- **Release Binary Size:** `1.34 MiB` (`1,401,344` bytes, stripped, thin LTO)
- **Idle CPU:** `0%` (microphone closed, worker thread blocked on channel)
- **RAM Note:** Every row below is the **total RAM for the entire process combined** (Rust app + Win32 UI + `tinylid` + `silero_vad` + active ASR model). Because the previous ASR pack is explicitly dropped (`self.loaded = None`) before loading the next one, **models are never stacked in RAM**.

| Stage | Load Time | 1s Silence Decode | Working Set (Total) | Private RAM (Total) |
| :--- | ---: | ---: | ---: | ---: |
| Baseline (idle, no models loaded) | — | — | 5.1 MiB | 0.8 MiB |
| After `tinylid.bin` + `silero_vad.onnx` | 38.6 ms | — | 13.6 MiB | 9.2 MiB |
| Active: `en-ru-uk.tzf` (English) | 258.2 ms | 1.2 ms | 64.7 MiB | 60.7 MiB |
| Swap to `hi-mr-ur.tzf` (Hindi) | 257.4 ms | 1.5 ms | 69.1 MiB | 64.0 MiB |
| Swap to `ta-te-kn-ml.tzf` (Malayalam) | 243.5 ms | 1.4 ms | 67.3 MiB | 62.4 MiB |
| Swap back to `en-ru-uk.tzf` (English) | 172.3 ms | 1.4 ms | 65.0 MiB | 59.8 MiB |

### Peak RAM & Audio Length Scaling

- **Peak measured RAM:** **69.1 MiB** Working Set (**64.0 MiB** Private RAM) while Hindi (`hi-mr-ur.tzf`) is active.
- **English active total:** **64.7 MiB** WS / **60.7 MiB** Private (~5 MiB app + ~8.5 MiB `tinylid`/VAD + ~51 MiB English model).
- **Minimum audio length:** **150 ms** (`2,400` samples at 16 kHz) — shorter accidental taps are ignored.
- **Maximum audio length:** **No hard cap**. During recording, audio is buffered in mono `f32` (~11.5 MiB/min at 48 kHz native mic rate), resampled to 16 kHz (~3.8 MiB/min), and freed immediately after transcription. `tinyasr::Transcription` processes long audio in VAD-split chunks using ~2–3 MiB constant internal RAM, and `tinylid` inspects up to 30 s of speech.

## Downloading Prebuilt Releases (GitHub Actions)

Every push to `main` builds a native `x86_64-pc-windows-msvc` release executable automatically via `.github/workflows/build.yml`.

1. Go to the repository's **Actions** tab (or **Releases** for tagged versions `v*`) and download **`tinyasr-dictate-win64.zip`**.
2. Extract it to any folder.
3. Download the TinyASR model files into a `models\` folder next to `tinyasr-dictate.exe`:
   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1
   ```
4. Launch `tinyasr-dictate.exe`.

## Models (`models\`)

Downloaded from `https://huggingface.co/TelegramMessenger/TinyASR` (not committed to git):

- `en-ru-uk.tzf` (36.49 MiB) — English
- `hi-mr-ur.tzf` (40.93 MiB) — Hindi
- `ta-te-kn-ml.tzf` (41.32 MiB) — Malayalam
- `silero_vad.onnx` (2.10 MiB) — Voice activity detection
- `tinylid.bin` (4.24 MiB) — Spoken language identification

## Usage

Launch `tinyasr-dictate.exe` — it sits quietly in the system tray:

1. Default hotkey is **`F8`** (**Hold to Talk**).
2. Right-click the tray icon and choose **Settings...** to pick any custom keyboard key, talk mode (**Hold to Talk** / **Press to Toggle**), language mode (**Auto** / **English** / **Hindi** / **Malayalam**), and text output mode (**Auto-Paste** / **Direct Type (`SendInput`)** / **Copy to Clipboard Only**).
3. Settings are saved to `tinyasr-dictate.cfg` next to the executable.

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
