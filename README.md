# TinyASR Dictate

An ultra-lightweight, native 64-bit Windows (`x86_64`) dictation app powered by Telegram's [TinyASR](https://github.com/dkaraush/tinyasr).

Ships configured for **English** out of the box, with dynamic support for **all 75 TinyASR languages** — no Electron, no webview, no cloud, and **0% idle CPU**.

## Highlights

- **Tiny binary:** `1.34 MiB` (`tinyasr-dictate.exe`, native 64-bit `x86_64`).
- **Low RAM (~60–69 MiB total active):** Keeps **only 1 ASR model pack loaded at a time**, freeing the previous model before loading the next. Optional `tinylid.bin` (~4.2 MiB) enables automatic spoken-language detection when multiple packs are installed.
- **0% idle CPU:** Microphone stream (`cpal` / WASAPI) opens only while recording; the worker thread sleeps on a channel when idle.
- **Custom global hotkey:** Pick any keyboard key via the Settings dialog (`WH_KEYBOARD_LL` hook).
- **Talk modes:** **Hold to Talk** or **Press to Toggle** (default hotkey: `F8`).
- **Dynamic languages:** Automatically discovers every `*.tzf` pack placed in `models\`. Works with English alone (`en-ru-uk.tzf`) or any combination of [TinyASR's 75 languages](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models) ([upstream GitHub](https://github.com/dkaraush/tinyasr)).
- **Output modes:**
  - **Auto-Paste (Clipboard)** — saves and restores your clipboard (most reliable for Unicode scripts).
  - **Direct Type (`SendInput`)** — types directly via `KEYEVENTF_UNICODE` without touching the clipboard.
  - **Copy to Clipboard Only** — leaves the transcript on the clipboard for manual pasting.
- **Minimal native UI:** Custom microphone tray icon (slate-teal = ready, crimson = listening, amber = transcribing), compact native Settings dialog, and a sleek click-through floating pill (**Listening...** with animated waveform / **Transcribing...** with pulsing dots) when active.

## Quick Start

1. Download **`tinyasr-dictate-win64.zip`** from the latest [Releases](https://github.com/YouFoundJK/TinyASR-dictationApp/releases) page and extract it.
2. Launch **`tinyasr-dictate.exe`** — English (`en-ru-uk.tzf`) and Silero VAD (`silero_vad.onnx`) are already bundled, so it works offline right away.
3. Hold **`F8`** to talk (release to transcribe). Right-click the tray icon and choose **Settings...** to change your hotkey, talk mode, language, or text output mode.

## Adding More Languages

TinyASR Dictate automatically discovers **any `.tzf` (or `.tzf.gz`) model pack** placed in `models\` (from [TelegramMessenger/TinyASR on Hugging Face](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models)). No recompilation needed — `.tzf.gz` files are decompressed automatically on startup, and `tinylid.bin` is downloaded automatically whenever more than one pack is present.

### Option 1: Drop `.tzf.gz` or `.tzf` files directly into `models\`

Download any `.tzf.gz` from [TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models), drop it straight into `models\`, and restart `tinyasr-dictate.exe`. Every language code in the filename (for example, `fr-de.tzf` → `fr`, `de`) appears in the **Language** menu automatically.

### Option 2: Use the download script

```powershell
# Example: English + French/German + Japanese (with auto language detection)
powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1 -Packs en-ru-uk,fr-de,ja -WithLid

# Example: English + Hindi/Marathi/Urdu + Tamil/Telugu/Kannada/Malayalam
powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1 -Packs en-ru-uk,hi-mr-ur,ta-te-kn-ml -WithLid
```

### Optional: Limit auto-detection candidates

By default, **Auto (detect)** chooses among all languages found in `models\*.tzf`. To restrict detection to a specific subset (for better accuracy with multilingual packs), set `lid_langs` in `tinyasr-dictate.cfg` next to the executable:

```ini
lang_mode=auto
lid_langs=en,de,fr
```

## Smart Formatting Voice Commands

When **Smart Formatting** is enabled (default: on — toggle from the tray menu or **Settings...**, or press **Voice Commands...** in the tray menu for a quick cheat sheet), a zero-RAM pure-Rust post-processor handles chainable spoken formatting cues in one breath:

| Category | Say | Output |
| :--- | :--- | :--- |
| **Bullets** | `bullet point`, `new bullet` | `\n- ` |
| **Numbered lists** | `item one` / `one,` *(most reliable at start)*, `number one`..`twenty`, `next item`, `no. 1`, `#1` | `\n1. `, `\n2. `, `\n3. ` |
| **Auto-increment** | `next item`, `next point`, `next number` | `\n<next>. ` |
| **Checklists** | `checkbox`, `checklist` | `\n- [ ] ` |
| **Line breaks** | `new line`, `next line`, `line break` / `new paragraph`, `paragraph break` | `\n` / `\n\n` |
| **Punctuation** | `question mark`, `exclamation mark`, `colon`, `semicolon`, `ellipsis` / `dot dot dot` | `?`, `!`, `:`, `;`, `...` |
| **Quotes & parens** | `open quote` / `close quote`, `open paren` / `close paren` | `"..."`, `(...)` |
| **Correction** | `scratch that` | Removes the previous phrase back to the last sentence/line break |
| **Cleanup** | Automatic | Strips standalone fillers (`um`, `uh`, `erm`, `hmm`), collapses stutters (`the the` → `the`), auto-capitalizes after breaks/markers |

> Common everyday words like **`task`** and **`to do`** are intentionally excluded to avoid false triggers.

## Hands-Free Mode & Debug Logging

Hands-Free Mode runs **independently** of your regular Hold/Toggle hotkey — when disarmed (default), the microphone stays closed at **0% idle CPU**.

- **Arming:** Toggle **Hands-Free Mode** in the tray menu, **or** hold/tap your hotkey and say **`wake up listener`**.
- **Disarming:** Toggle it off in the tray menu, **or** say **`stop listening`** / **`go to sleep`** as a standalone phrase.
- **Speaker protection:**
  - **Auto-Pause Media (Hands-Free)** pauses active speaker playback when arming (and resumes it on disarm if TinyASR paused it).
  - A passive **WASAPI loopback gate** automatically suppresses VAD while audio is coming out of your speakers.
- **Manual override:** Pressing your regular Hold/Toggle hotkey while Hands-Free is armed cleanly reuses the already-open microphone stream (with a 320 ms pre-roll buffer so the first syllable isn't clipped).
- **Opt-in Debug Logging (`debug_log=false` by default):** Toggle **Debug Logging (`tinyasr-debug.log`)** in the tray menu or **Settings...** to record numeric metrics only (`mic_rms`, `spk_rms`, `vad_prob`, durations, inference time, character count) — **never** raw audio or transcript text. Auto-rotates at 5 MiB.

## Flow Launcher (Jarvis Mode)

Route spoken commands straight into [Flow Launcher](https://www.flowlauncher.com/) with **0 extra RAM**, **zero hardcoded personal paths**, and full safety:

- **Exact wake phrase:** Start any utterance (manual hotkey or Hands-Free) with **`Hey Jarvis, ...`** or **`Hey Launcher, ...`** (customizable via `flow_launcher_wake_words`). Speech without your exact wake phrase is always dictated normally.
- **How it works:** Opens Flow Launcher with your configured hotkey (default `Alt+S`), verifies Flow Launcher actually took focus before pasting, clears any prior query, and pastes the resolved command **without pressing Enter** — you always confirm with `Enter` or cancel with `Esc`.
- **Automatic context discovery (hot-reloaded by file mtime):**
  - **Flow Launcher plugin keywords** from `%APPDATA%\FlowLauncher\Settings\Settings.json` (Shell, Remind Me, Process Killer, Windows Settings).
  - **Explorer Quick Access Links** from Flow Launcher's Explorer plugin settings.
  - **SSH host aliases** from `%USERPROFILE%\.ssh\config`.
  - **Windows Known Folders** (`downloads`, `desktop`, `documents`, `pictures`, `music`, `videos`).
- **Natural-language & fuzzy routing:**
  - **SSH:** `"Hey Jarvis, ssh <host>"` → phonetic/fuzzy-matches `~/.ssh/config` → `> ssh <host>`.
  - **Remind Me / Alarms / Timers (full-sentence intent + slot extraction):** `"set reminder in three minutes"`, `"please add a reminder after 5 minutes to check the build"`, `"remind me to call mom at 7 pm"`, `"set an alarm for 6:30 am"`, `"set a timer for 1 hour and 30 minutes"`, `"show my reminders"` → `remind add ...` / `remind list`. *(Strictly triggered by `remind`/`reminder`/`alarm`/`timer` — never by ambiguous phrases like `"wake me up"`.)*
  - **Active Explorer folder (`{cwd}`):** `"Hey Jarvis, open vscode here"`, `"rscode here"`, `"terminal here"` automatically grab the active Windows 10/11 File Explorer tab's path before opening Flow Launcher. You can also use `{cwd}` in custom `[commands]` templates.
  - **Folders & Apps:** `"open folder <name>"` fuzzy-matches Quick Access Links & Known Folders; generic `"open <app>"` only matches exact Known Folders / Quick Access names so apps like `"open camera"` or `"open spotify"` are never hijacked.
- **Single config file (`tinyasr-dictate.cfg`):** Right-click the tray icon and choose **Edit Config & Commands...** to customize `flow_launcher_enabled`, `flow_launcher_hotkey`, `flow_launcher_wake_words`, and optional overrides under `[commands]`:

```ini
flow_launcher_enabled=true
flow_launcher_hotkey=Alt+S
flow_launcher_wake_words=hey jarvis,hey launcher

[commands]
ssh prod = > ssh root@prod.example.com
open notes = obsidian
```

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

- **Peak measured RAM (3-pack swap test):** **69.1 MiB** Working Set (**64.0 MiB** Private RAM).
- **Single English pack total:** **64.7 MiB** WS / **60.7 MiB** Private (~5 MiB app + ~8.5 MiB `tinylid`/VAD + ~51 MiB model; ~5 MiB lower without `tinylid.bin`).
- **Minimum audio length:** **150 ms** (`2,400` samples at 16 kHz) — shorter accidental taps are ignored.
- **Maximum audio length:** **No hard cap**. During recording, audio is buffered in mono `f32` (~11.5 MiB/min at 48 kHz native mic rate), resampled to 16 kHz (~3.8 MiB/min), and freed immediately after transcription. `tinyasr::Transcription` processes long audio in VAD-split chunks using ~2–3 MiB constant internal RAM, and `tinylid` inspects up to 30 s of speech.
- **Memory-leak check (`verify_no_memory_leak`):** Across 10 consecutive cycles of decoding, `Auto (detect)` language ID, and swapping between 3 model packs, RAM stayed flat (**70.5 MiB WS / 65.8 MiB Private** at cycle 2 → **70.0 MiB WS / 65.4 MiB Private** at cycle 10, delta **`-0.42 MiB`**).

## Verifying Releases

Release binaries include `SHA256SUMS.txt` and GitHub build provenance attestations. Verify with the [GitHub CLI](https://cli.github.com/):

```powershell
gh attestation verify tinyasr-dictate-win64.zip -R YouFoundJK/TinyASR-dictationApp
```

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
