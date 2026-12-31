<div align="center">

# TinyJarvis

**Ultra-lightweight, offline-first voice assistant & dictation hub for Windows.**

Powered by [TinyASR](https://github.com/dkaraush/tinyasr) · Native Rust & Win32 · Zero Electron · Zero Cloud

[![Platform](https://img.shields.io/badge/platform-Windows%20x64-0078D4?style=flat-square&logo=windows)](https://github.com/YouFoundJK/TinyASR-dictationApp/releases)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust-DEA584?style=flat-square&logo=rust)](Cargo.toml)
[![Binary Size](https://img.shields.io/badge/binary-2.22%20MiB-2ea44f?style=flat-square)](#benchmarks--resource-footprint)
[![Idle CPU](https://img.shields.io/badge/idle%20CPU-0%25-2ea44f?style=flat-square)](#benchmarks--resource-footprint)
[![Languages](https://img.shields.io/badge/languages-75%20offline-6f42c1?style=flat-square)](#adding-more-languages)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](LICENSE)

[Quick Start](#quick-start) · [Voice Commands](#native-voice-commands--safety) · [Command Palette](#silent-nighttime-command-palette-alts) · [Hands-Free & AEC](#hands-free-mode-audio--debug-logging) · [Config](#configuration-tinyjarviscfg) · [Benchmarks](#benchmarks--resource-footprint)

</div>

---

**TinyJarvis** turns a single `2.22 MiB` native Windows executable into an offline voice dictation engine, hands-free desktop assistant, silent `Alt+S` command palette, scheduled alarm manager, and optional local LLM + TTS companion — running at **0% idle CPU** and **~52–69 MiB active RAM** (depending on whether language auto-detection is loaded).

## Why TinyJarvis?

| Pillar | What You Get |
| :--- | :--- |
| **Offline Dictation** | Hold-to-talk or toggle (`F8` default) with Smart Formatting, live waveform pill, Auto-Paste / Direct Type / Clipboard output, and single-model swapping across **75 languages**. |
| **Hands-Free Mode** | Armed on demand with Silero VAD, neural End-of-Turn (EOU), pure-Rust **Acoustic Echo Cancellation** (`src/aec.rs`), WASAPI loopback speaker protection, auto-pause media, and idle auto-sleep. |
| **Native Voice Commands** | Pure-Rust command routing (`launcher_backend=native`, default) via `"Hey Jarvis, ..."`, `"Hey System, ..."`, or `"Hey Launcher, ..."` — config-only catalogs, lazy browser bookmarks, Explorer `{cwd}`, SSH aliases, and **2-tier safety**. |
| **Silent Command Palette** | Press **`Alt+S`** for a minimal dark/light Win32 command bar with Explorer `{cwd}` capture. Executes silently (no earcons, no TTS) and exits immediately. |
| **Alarms, Local LLM & TTS** | Native Windows 11 scheduled alarms/timers (`WpnService`), on-demand local OpenAI-compatible HTTP LLM (`localhost:39090`), and zero-idle-RAM Windows SAPI TTS. |

## Architecture at a Glance

Heavy Windows OS subsystems never sit resident in the tray process. Editable UI, WinRT toast scheduling, and COM speech run in short-lived **self-spawned child processes** invoked before `CreateMutexW`, then exit immediately so Windows unloads `TextInputFramework.dll`, `Windows.UI.Notifications.dll`, and `sapi.dll`.

```mermaid
flowchart LR
    subgraph Tray["Resident Process · tinyjarvis.exe"]
        direction TB
        MIC["Mic / WASAPI Loopback"] --> AEC["Pure-Rust AEC + Silero VAD / EOU"]
        AEC --> ASR["1 Active ASR Pack (.tzf)\n+ Lazy tinylid.bin"]
        ASR --> FMT["Smart Formatting\n& Phonetic Matcher"]
        FMT --> ROUTER["Native Command Router\n(Tier A / Tier B Safety)"]
    end

    ROUTER -- "Hold / Toggle / Paste" --> WIN["Active Window"]
    ROUTER -. "self-spawn & exit" .-> PAL["--palette (Alt+S)"]
    ROUTER -. "self-spawn & exit" .-> ALM["--alarm-add / list / cancel"]
    ROUTER -. "self-spawn & exit" .-> TTS["--tts (SAPI stdin)"]
    ROUTER -. "on-demand HTTP" .-> LLM["Local LLM\n127.0.0.1:39090"]
```

## Quick Start

1. Download **`tinyjarvis-win64.zip`** from the latest [Releases](https://github.com/YouFoundJK/TinyASR-dictationApp/releases) page and extract it.
2. Run **`tinyjarvis.exe`** — English (`en-ru-uk.tzf`), Silero VAD (`silero_vad.onnx`), and a starter `tinyjarvis.cfg` are bundled so everything works offline immediately.
3. Try the core workflows:
   - **Hold `F8`** to dictate (release to transcribe).
   - **Press `Alt+S`** to open the silent nighttime command palette.
   - Say **`wake up listener`** (while holding/tapping `F8`) to arm **Hands-Free Mode**.
   - Say **`Hey Jarvis, open downloads`**, **`Hey System, volume up`**, or **`Hey Jarvis, remind me in 5 minutes to check the build`**.
4. Right-click the tray icon to open **Settings...**, **Voice Commands...**, **Hands-Free Mode**, **Show Result Toast Pill**, and **Edit Config & Commands...**.

### Minimalist Win32 UI

- **Color-coded tray icon:** slate-teal = ready · emerald = Hands-Free armed · crimson = listening · amber = transcribing.
- **3-stage click-through floating pill:** **Listening...** (live mic waveform) → **Transcribing...** (pulsing dots) → static **Result Toast** (executed command, 1-line transcript preview, or errors).
- **2-tier confirmation pill:** Amber **Confirm** pill for destructive/elevated commands.
- **Auto Light/Dark theme:** Matches Windows across **Settings...**, **Voice Commands...**, and the `Alt+S` palette.

---

## Native Voice Commands & Safety

With `launcher_backend=native` (the default), spoken commands are resolved and executed directly in pure Rust — reclaiming **~242–354 MiB RAM** compared to keeping Flow Launcher running.

- **Exact wake phrases:** Start any utterance (manual hotkey or Hands-Free) with **`Hey Jarvis, ...`**, **`Hey System, ...`**, or **`Hey Launcher, ...`** (customizable via `flow_launcher_wake_words`, with phonetic matching via `src/phonetic.rs`). Speech without an exact wake phrase is always dictated normally.
- **Explicit, hot-reloaded catalogs (zero background indexing):**
  - `[sites]`, `[apps]`, `[folders]`, and `[commands]` in `tinyjarvis.cfg` — no Start Menu or full-disk crawling.
  - Built-in site shortcuts & bidirectional web search (`"youtube rust async"`, `"search rust on youtube"`).
  - Lazy Chromium `Bookmarks` JSON lookup (Edge / Chrome / Brave, capped at 2 MiB / 500 entries; toggle via `bookmarks_enabled`).
  - SSH host aliases from `%USERPROFILE%\.ssh\config`.
  - Active Windows 10/11 File Explorer folder capture (`{cwd}`): e.g. `"Hey Jarvis, open vscode here"` or `"terminal here"`.
- **2-Tier Safety Model:**
  - **Tier A (safe / reversible):** Executes immediately with an emerald toast pill and optional soft procedural earcon chime (`earcons_enabled=true`). Enable **`tts_confirm_commands=true`** (off by default) to replace chimes with spoken Windows TTS confirmations.
  - **Tier B (destructive / elevated):** `shutdown`, `restart`, `sleep`, `hibernate`, `logoff`, `empty trash`, `kill`, and `run` arm a **6.5 s Amber Confirm pill** — confirm with `Enter` / `"confirm"`, or abort with `Esc` / `"cancel"`.
- **Instant media & volume controls:** `"play"` / `"pause"` / `"resume"`, `"volume up"` / `"volume down"` / `"sound up"` / `"sound down"` / `"louder"` / `"quieter"` (optional step, e.g. `"sound up 20"`), `"mute"` / `"unmute"`.
- **Native Windows 11 Scheduled Alarms & Reminders (`WpnService`):** Pushes directly into Windows `ScheduledToastNotification` with looping alarm audio and native Snooze/Dismiss (`"remind me in 5 min to stretch"`, `"set an alarm for 6:30 am"`, `"set a timer for 1 hour and 30 minutes"`, `"show my reminders"`, `"cancel all alarms"`). Strictly triggered by `remind` / `reminder` / `alarm` / `timer`.

---

## Silent Nighttime Command Palette (`Alt+S`)

Press **`Alt+S`** (configurable via `flow_launcher_hotkey`; disable via `palette_hotkey_enabled=false`) to launch `tinyjarvis.exe --palette`:

- Runs as a short-lived child process and exits immediately after execution.
- Captures the foreground Explorer folder (`{cwd}`) before taking focus.
- Always executes **silently** (no earcons, no TTS).
- Expands cleanly to display responses from local LLM queries (`ask ...`) and alarm lists.

---

## Optional Local LLM & Windows SAPI TTS

No model or server is bundled or kept in memory. When invoked (`"ask <question>"` or selection rewrites such as `"fix grammar"` / `"make concise"`), TinyJarvis sends a plain HTTP/1.1 `POST` with strict timeouts and a **512 KiB** response cap to any local OpenAI-compatible server:

```ini
llm_endpoint=http://127.0.0.1:39090/v1/chat/completions
llm_model=                # blank = auto-discover first model from /v1/models
tts_mode=voice_only       # voice_only (silent for Alt+S) | always | off
tts_voice=                # optional substring filter (e.g. Hazel, David, Zira)
tts_confirm_commands=false
```

Answers are spoken via self-spawned `tinyjarvis.exe --tts` reading UTF-8 from `stdin` (0 idle RAM in the tray process).

---

## Hands-Free Mode, Audio & Debug Logging

Hands-Free Mode runs **independently** of your regular Hold/Toggle hotkey — when disarmed (default), the microphone stays closed at **0% idle CPU**.

- **Arm / Disarm:** Toggle **Hands-Free Mode** in the tray menu, or say **`wake up listener`** / **`stop listening`** (`go to sleep`). Idle auto-sleep disarms after `hands_free_idle_sleep_mins=25` minutes of inactivity (`0` disables).
- **Voice cheat sheet:** Say **`show voice commands`** / **`voice commands help`** to open the scrollable reference window.
- **Standalone key phrases** (hot-reloaded, phonetic match, ignored inside normal sentences; leave blank to disable):
  - `enter_phrases=press enter,hit enter,send prompt,submit now`
  - `escape_phrases=press escape,hit escape`
- **AEC & speaker protection:**
  - Pure-Rust frequency-domain **Acoustic Echo Cancellation** (`src/aec.rs`: two-path overlap-save PBFDAF + 16-subband residual suppressor + lock-free WASAPI loopback ring with zero FFT CPU when silent).
  - Auto-reconnects if the audio stream resets or the default output device changes.
  - Optional strict gate (`hands_free_strict_speaker_gate=false` default) blocks all Hands-Free barge-in while speakers are playing.
  - **Auto-Pause Media (Hands-Free)** pauses active playback while you speak and resumes afterward. *(VLC tip: bind **Play/Pause** under **Tools → Preferences → Hotkeys → Global** and restart VLC.)*
- **Manual override:** Pressing your Hold/Toggle hotkey while Hands-Free is armed cleanly reuses the open mic stream with a pre-roll buffer so the first syllable is never clipped.
- **Opt-in Debug Logging (`debug_log=off` default):** **`off`** (0% overhead), **`stats`** (10-minute CPU/RAM snapshots + errors only), or **`full`** (numeric VAD/EOU/audio metrics). **Never** logs raw audio or transcript text. Auto-rotates at 5 MiB.

---

## Smart Formatting Voice Commands

When **Smart Formatting** is enabled (default: on), a zero-RAM pure-Rust post-processor handles chainable spoken cues in one breath:

| Category | Say | Output |
| :--- | :--- | :--- |
| **Bullets** | `bullet point`, `new bullet` | `\n- ` |
| **Numbered lists** | `item one` / `one,` *(most reliable at start)*, `number one`..`twenty`, `no. 1`, `#1` | `\n1. `, `\n2. `, `\n3. ` |
| **Auto-increment** | `next item`, `next point`, `next number` | `\n<next>. ` |
| **Checklists** | `checkbox`, `checklist` | `\n- [ ] ` |
| **Line breaks** | `new line`, `next line`, `line break` / `new paragraph`, `paragraph break` | `\n` / `\n\n` |
| **Punctuation** | `question mark`, `exclamation mark`, `colon`, `semicolon`, `ellipsis` / `dot dot dot` | `?`, `!`, `:`, `;`, `...` |
| **Quotes & parens** | `open quote` / `close quote`, `open paren` / `close paren` | `"..."`, `(...)` |
| **Correction** | `scratch that` | Removes the previous phrase back to the last sentence/line break |
| **Cleanup** | Automatic | Strips standalone fillers (`um`, `uh`, `erm`, `hmm`), collapses stutters (`the the` → `the`), auto-capitalizes after breaks/markers |

> Common everyday words like **`task`** and **`to do`** are intentionally excluded to avoid false triggers. Standalone line breaks paste via clipboard in Auto-Paste mode (or `Shift+Enter` in Direct Type mode) so chat prompts are never accidentally submitted.

---

## Configuration (`tinyjarvis.cfg`)

Right-click the tray icon and choose **Edit Config & Commands...** (full commented template in [`tinyjarvis.example.cfg`](tinyjarvis.example.cfg)):

```ini
launcher_backend=native
flow_launcher_hotkey=Alt+S
flow_launcher_wake_words=hey jarvis,hey system,hey launcher
earcons_enabled=true
show_result_pill=true

[sites]
# name = home_url | search_url_with_{q:url}
docs = https://docs.rs | https://docs.rs/releases/search?query={q:url}

[apps]
vscode = code
terminal = wt.exe

[folders]
downloads = %USERPROFILE%\Downloads
desktop = %USERPROFILE%\Desktop

[commands]
# Native prefixes: url:, cmd:, app:, folder:, confirm:, or legacy Flow `> `
ssh prod = cmd:wt ssh root@prod.example.com
kill {app} = confirm:kill:{app}
vscode here = cmd:code "{cwd}"
terminal here = cmd:wt -d "{cwd}"
```

- **Hot-reloaded live:** `[sites]`, `[apps]`, `[folders]`, `[commands]`, `enter_phrases` / `escape_phrases`, `~/.ssh/config`, browser `Bookmarks`, and tray/**Settings...** toggles apply without restarting.
- **Restart required:** Hand-edited top-level startup keys such as `flow_launcher_wake_words`, `flow_launcher_hotkey`, `lid_langs`, and `threads`.

<details>
<summary><strong>Legacy Flow Launcher Bridge (<code>launcher_backend=flow</code>)</strong></summary>

Prefer routing commands into [Flow Launcher](https://www.flowlauncher.com/)? Set `launcher_backend=flow` in `tinyjarvis.cfg`. TinyJarvis hot-reloads Flow Launcher plugin keywords and Explorer Quick Access Links from `%APPDATA%\FlowLauncher\Settings\Settings.json`, opens Flow Launcher via `flow_launcher_hotkey`, verifies `Flow.Launcher.exe` took focus, clears any prior query, and pastes the resolved command **without pressing Enter**.

</details>

---

## Adding More Languages

TinyJarvis automatically discovers **any `.tzf` (or `.tzf.gz`) model pack** placed in `models\` (from [TelegramMessenger/TinyASR on Hugging Face](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models); [upstream GitHub](https://github.com/dkaraush/tinyasr)). `.tzf.gz` files decompress automatically on startup, and `tinylid.bin` downloads automatically when more than one pack is present.

```powershell
# Example: English + French/German + Japanese (with auto language detection)
powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1 -Packs en-ru-uk,fr-de,ja -WithLid
```

To restrict auto-detection to a subset of installed languages (or pin one language so `tinylid.bin` stays unloaded):

```ini
lang_mode=auto
lid_langs=en,de,fr
```

---

## Benchmarks & Resource Footprint

Measured with `cargo test --release -- --nocapture --test-threads=1` (`verify_models_swap_and_ram`) on Windows x64 using a 1-second (`16,000` sample) 16 kHz silent clip across 3 separate model packs to verify single-model swapping:

- **Release binary size:** `2.22 MiB` (`2,327,040` bytes, stripped, thin LTO)
- **Idle CPU:** `0%` (microphone closed, worker thread blocked on channel)
- **RAM note:** Every row below is **total process RAM** (Rust app + Win32 UI + `tinylid` + `silero_vad` + active ASR model). Pinning `lang_mode` to a fixed language keeps `tinylid.bin` unloaded (**~7–9 MiB lower Private RAM**).

| Stage | Load Time | 1s Silence Decode | Working Set (Total) | Private RAM (Total) |
| :--- | ---: | ---: | ---: | ---: |
| Baseline (idle, no models loaded) | — | — | 5.4 MiB | 1.2 MiB |
| After `tinylid.bin` + `silero_vad.onnx` | 40.6 ms | — | 14.0 MiB | 9.3 MiB |
| Active: `en-ru-uk.tzf` | 214.6 ms | 2.0 ms | 63.7 MiB | 59.4 MiB |
| Swap to `hi-mr-ur.tzf` | 195.3 ms | 1.9 ms | 68.5 MiB | 64.0 MiB |
| Swap to `ta-te-kn-ml.tzf` | 187.1 ms | 2.0 ms | 67.8 MiB | 62.2 MiB |
| Swap back to `en-ru-uk.tzf` | 189.7 ms | 1.9 ms | 66.8 MiB | 61.2 MiB |

- **Peak measured RAM (3-pack swap test):** **68.5 MiB** Working Set (**64.0 MiB** Private RAM)
- **Minimum audio length:** **150 ms** (`2,400` samples at 16 kHz) — shorter accidental taps are ignored
- **Memory-leak check (`verify_no_memory_leak`):** Across 10 consecutive cycles of decoding, `Auto (detect)` language ID, and swapping between 3 model packs, RAM stayed flat (**68.1 MiB WS / 62.6 MiB Private** at cycle 2 → **66.6 MiB WS / 61.1 MiB Private** at cycle 10, delta **`-1.49 MiB`**)

---

## Verifying Releases

Release binaries include `SHA256SUMS.txt` and GitHub build provenance attestations. Verify with the [GitHub CLI](https://cli.github.com/):

```powershell
gh attestation verify tinyjarvis-win64.zip -R YouFoundJK/TinyASR-dictationApp
```

## Building from Source

On Windows with MSVC + Windows SDK (or MinGW-w64 via `rust-toolchain.toml`):

```powershell
cargo build --release
cargo test --release -- --nocapture --test-threads=1
```

## License

TinyJarvis is licensed under the [MIT License](LICENSE).

- Vendored `tinyasr` (`vendor/tinyasr`) and Telegram TinyASR model weights remain under the **Apache License 2.0** (see `vendor/tinyasr/LICENSE`).
- Silero VAD (`silero_vad.onnx`) is licensed under the **MIT License**.
