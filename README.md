# TinyASR Dictate

An ultra-lightweight, native 64-bit Windows (`x86_64`) **offline voice dictation & desktop voice command assistant** powered by Telegram's [TinyASR](https://github.com/dkaraush/tinyasr).

Ships ready for **English** out of the box with dynamic support for **all 75 TinyASR languages** — no Electron, no webview, no cloud, **0% idle CPU**, and **~60–69 MiB active RAM**.

## Highlights

- **Tiny native binary:** `1.83 MiB` (`tinyasr-dictate.exe`, stripped, thin LTO, Windows `x86_64`).
- **Low RAM (~52–62 MiB active, lazy `tinylid`):** Keeps **only 1 ASR model pack loaded at a time**, freeing the previous model before loading the next. Optional `tinylid.bin` is **strictly lazy-loaded** only when `lang_mode=auto` and unloaded when switching to a fixed language (~7–9 MiB Private RAM saved; startup in ~170 µs).
- **0% idle CPU:** Microphone stays closed when idle (or disarmed); the worker thread sleeps on a channel.
- **Push-to-talk & Hands-Free Mode:**
  - **Hold to Talk** or **Press to Toggle** on any global hotkey (`F8` default).
  - Independent **Hands-Free Mode** with Silero VAD, neural End-of-Turn (EOU) pause detection, pure-Rust frequency-domain Acoustic Echo Cancellation (`src/aec.rs`, two-path overlap-save PBFDAF + 16-subband residual suppressor + lock-free WASAPI loopback ring with zero FFT CPU when silent), and speech-triggered media auto-pause/resume.
- **Native Voice Commands & Flow Launcher Independence (`launcher_backend=native`):** Route spoken commands (`"Hey Jarvis, ..."`, `"Hey System, ..."`, `"Hey Launcher, ..."`) natively in pure Rust — reclaiming **~242–354 MiB RAM** vs Flow Launcher (legacy `launcher_backend=flow` still supported).
  - **Explicit config-only catalogs** (`[sites]`, `[apps]`, `[folders]`, `[commands]` in `tinyasr-dictate.cfg`) with zero Start Menu / folder indexing, plus lazy browser `Bookmarks` JSON lookup (Edge / Chrome / Brave) and bidirectional web search (`"youtube rust async"`, `"search rust on youtube"`).
  - **2-Tier Safety:** Tier A (safe/reversible) executes immediately with an emerald toast pill and optional soft low-mid marimba earcon (or spoken Windows TTS confirmation via the off-by-default `Speak Command Confirmations (TTS)` / `tts_confirm_commands` toggle, which completely mutes chimes); Tier B (`shutdown`, `restart`, `sleep`, `hibernate`, `logoff`, `empty trash`, `kill`, `run`) arms a 6.5 s Amber Confirm pill (`Enter` / `Esc` or voice `"confirm"` / `"cancel"`).
- **Silent Nighttime Command Palette (`Alt+S` -> `tinyasr-dictate.exe --palette`):** Single-binary self-spawned child (0 bytes idle RAM in the tray process) that opens a minimal dark/light Win32 command bar with pure-COM Explorer `{cwd}` capture, executes silently (no earcons, no TTS), and exits immediately so Windows unloads `TextInputFramework.dll` completely.
- **Native Windows 11 Scheduled Alarms/Reminders (`WpnService`):** Pushes reminders/alarms/timers directly into Windows `ScheduledToastNotification` with looping alarm audio and native system Snooze/Dismiss (`"remind me in 5 min..."`, `"set alarm for 6:30 am"`, `"show my reminders"`, `"cancel all alarms"`).
- **On-Demand `localhost:39090` LLM + Zero-Idle-RAM Windows SAPI TTS:** `"ask <question>"` and selection rewrites (`"fix grammar"`, `"make concise"`) call `http://127.0.0.1:39090/v1/chat/completions` over plain HTTP (0 permanent RAM) and read back answers via self-spawned `tinyasr-dictate.exe --tts` (`tts_mode=voice_only` keeps `Alt+S` silent; supports `tts_voice` substring selection).
- **Smart Formatting:** Zero-RAM pure-Rust post-processing for spoken bullets, numbered/auto-incremented lists, checklists, line/paragraph breaks, punctuation, `scratch that`, and filler/stutter cleanup.
- **Minimal native Win32 UI:**
  - Color-coded tray icon (slate-teal = ready, emerald = Hands-Free armed, crimson = listening, amber = transcribing).
  - **3-stage click-through floating pill:** **Listening...** (live mic waveform) → **Transcribing...** (pulsing dots) → toggleable static **Result Toast** showing the executed command, a 1-line transcript preview, or errors.
  - Automatic Windows Light/Dark theme matching across **Settings...** and the scrollable **Voice Commands...** reference window.
- **Flexible output modes:** **Auto-Paste (Clipboard)** (preserves/restores clipboard), **Direct Type (`SendInput`)**, or **Copy to Clipboard Only**.
- **Single config file:** All settings and custom `[commands]` live in `tinyasr-dictate.cfg` next to the executable (a commented default template is included in every release zip and in [`tinyasr-dictate.example.cfg`](tinyasr-dictate.example.cfg)).

## Quick Start

1. Download **`tinyasr-dictate-win64.zip`** from the latest [Releases](https://github.com/YouFoundJK/TinyASR-dictationApp/releases) page and extract it.
2. Launch **`tinyasr-dictate.exe`** — English (`en-ru-uk.tzf`), Silero VAD (`silero_vad.onnx`), and a starter `tinyasr-dictate.cfg` are bundled so it works offline immediately.
3. Hold **`F8`** to dictate (release to transcribe), or try:
   - **`wake up listener`** (while holding/tapping your hotkey) to arm **Hands-Free Mode**.
   - **`Hey Jarvis, open downloads`** or **`Hey Jarvis, set reminder in 3 minutes`** to drive **Flow Launcher**.
4. Right-click the tray icon to access **Settings...**, **Voice Commands...**, **Hands-Free Mode**, **Show Result Toast Pill**, and **Edit Config & Commands...**.

## Adding More Languages

TinyASR Dictate automatically discovers **any `.tzf` (or `.tzf.gz`) model pack** placed in `models\` (from [TelegramMessenger/TinyASR on Hugging Face](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models); [upstream GitHub](https://github.com/dkaraush/tinyasr)). No recompilation needed — `.tzf.gz` files are decompressed automatically on startup, and `tinylid.bin` is downloaded automatically whenever more than one pack is present.

### Option 1: Drop `.tzf.gz` or `.tzf` files directly into `models\`

Download any `.tzf.gz` from [TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models), drop it into `models\`, and restart `tinyasr-dictate.exe`. Every language code in the filename (for example, `fr-de.tzf` → `fr`, `de`) appears in the **Language** menu automatically.

### Option 2: Use the download script

```powershell
# Example: English + French/German + Japanese (with auto language detection)
powershell -ExecutionPolicy Bypass -File scripts\download_models.ps1 -Packs en-ru-uk,fr-de,ja -WithLid
```

### Optional: Limit auto-detection candidates

By default, **Auto (detect)** chooses among all languages found in `models\*.tzf`. To restrict detection to a specific subset, set `lid_langs` in `tinyasr-dictate.cfg`:

```ini
lang_mode=auto
lid_langs=en,de,fr
```

## Smart Formatting Voice Commands

When **Smart Formatting** is enabled (default: on — toggle from the tray menu or **Settings...**, or open **Voice Commands...** from the tray menu for a quick cheat sheet), a zero-RAM pure-Rust post-processor handles chainable spoken formatting cues in one breath:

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

## Hands-Free Mode & Debug Logging

Hands-Free Mode runs **independently** of your regular Hold/Toggle hotkey — when disarmed (default), the microphone stays closed at **0% idle CPU**.

- **Arming:** Toggle **Hands-Free Mode** in the tray menu, **or** hold/tap your hotkey and say **`wake up listener`**.
- **Disarming:** Toggle it off in the tray menu, **or** say **`stop listening`** / **`go to sleep`** as a standalone phrase.
- **Voice cheat sheet:** Say **`show voice commands`** / **`voice commands help`** to open the scrollable reference window.
- **1-step standalone keys:** Say **`press enter`** / **`hit enter`** / **`send prompt`** / **`submit now`** (sends `Enter`) or **`press escape`** / **`hit escape`** (sends `Esc`) as a silence-isolated standalone utterance (with phonetic matching in `src/phonetic.rs` so ASR variants like *"Press Ender"* still work, while mid-sentence mentions are dictated normally).
- **Speaker protection & auto-reconnect:**
  - A passive **WASAPI loopback gate** (with peak-hold envelope and adaptive bleed gain) suppresses VAD when audio comes from your speakers, and **automatically reconnects** if the audio stream resets or the default output device changes.
  - **Auto-Pause Media (Hands-Free)** pauses active playback when you start speaking and resumes smoothly afterward (**~1.0 s** total delay after a finished sentence, **~2.0 s** if EOU re-probed or waited for a breath).
  - *Tip for VLC:* Set **Play/Pause** under VLC **Tools → Preferences → Hotkeys → Global** (and restart VLC) so VLC responds to background media keys just like Chrome/YouTube/Spotify.
- **Manual override:** Pressing your regular Hold/Toggle hotkey while Hands-Free is armed cleanly reuses the already-open microphone stream (with a pre-roll buffer so the first syllable isn't clipped).
- **Opt-in Debug Logging (`debug_log=off` by default):** Choose **`off`** (0% overhead), **`stats`** (10-minute CPU/RAM snapshots + errors only, ideal for multi-day soak tests), or **`full`** (all numeric VAD/EOU/audio metrics) in the tray menu or **Settings...** — **never** logs raw audio or transcript text. Auto-rotates at 5 MiB.

## Flow Launcher (Jarvis Mode) & Configuration

Route spoken commands straight into [Flow Launcher](https://www.flowlauncher.com/) with **0 extra RAM**, **zero hardcoded personal paths**, and full safety:

- **Exact wake phrase:** Start any utterance (manual hotkey or Hands-Free) with **`Hey System, ...`** or **`Hey Launcher, ...`** (customizable via `flow_launcher_wake_words`, with phonetic matching via `src/phonetic.rs`). Speech without your exact wake phrase is always dictated normally.
- **Safe delivery:** Opens Flow Launcher with your configured hotkey (`Alt+S` default; Flow Launcher's own default is `Alt+Space`), verifies `Flow.Launcher.exe` actually took focus before pasting, clears any prior query, and pastes the resolved command **without pressing Enter** — you always confirm with `Enter` or cancel with `Esc`.
- **Automatic context discovery (hot-reloaded by file mtime):**
  - **Flow Launcher plugin keywords** from `%APPDATA%\FlowLauncher\Settings\Settings.json` (Shell, Remind Me, Process Killer, Windows Settings).
  - **Explorer Quick Access Links** from Flow Launcher's Explorer plugin settings.
  - **SSH host aliases** from `%USERPROFILE%\.ssh\config`.
  - **Windows Known Folders** (`downloads`, `desktop`, `documents`, `pictures`, `music`, `videos`).
- **Instant volume & media controls** (executes immediately with emerald toast feedback): **`"Hey System, play"`** (toggles play/pause; `pause` / `resume` also supported), **`"sound up"`** / **`"sound down"`** / **`"volume up"`** / **`"volume down"`** / **`"louder"`** / **`"quieter"`** (default ±10%, or specify a number like `"sound up 20"`), **`"mute"`** / **`"unmute"`**.
- **Built-in natural-language & fuzzy routing:**
  - **Remind Me / Alarms / Timers:** Full-sentence intent + slot extraction (`"set reminder in three minutes"`, `"please add a reminder after 5 minutes to check the build"`, `"remind me to call mom at 7 pm"`, `"set an alarm for 6:30 am"`, `"set a timer for 1 hour and 30 minutes"`, `"show my reminders"` → `remind add ...` / `remind list`). Strictly triggered by `remind` / `reminder` / `alarm` / `timer` — never by ambiguous phrases like `"wake me up"`.
  - **Active Explorer folder (`{cwd}`):** `"Hey Jarvis, open vscode here"`, `"rscode here"`, `"terminal here"` automatically grab the active Windows 10/11 File Explorer tab's path before opening Flow Launcher. You can also use `{cwd}` in custom `[commands]` templates.
  - **SSH:** `"Hey Jarvis, ssh <host>"` → phonetic/fuzzy-matches `~/.ssh/config` → `> ssh <host>`.
  - **Folders & Apps:** `"open folder <name>"` / `"go to <name>"` fuzzy-matches Quick Access Links & Known Folders; generic `"open <target>"` only matches exact Known Folders / Quick Access names so apps like `"open camera"` or `"open spotify"` are never hijacked.
  - **Installed plugins:** `run <cmd>`, `shell <cmd>`, `terminal <cmd>`, `kill <app>`, `force close <app>`, `settings <query>`.

### Single config file (`tinyasr-dictate.cfg`)

Right-click the tray icon and choose **Edit Config & Commands...** to edit `tinyasr-dictate.cfg` (also see [`tinyasr-dictate.example.cfg`](tinyasr-dictate.example.cfg)):

```ini
flow_launcher_enabled=true
flow_launcher_hotkey=Alt+S
flow_launcher_wake_words=hey jarvis,hey launcher
show_result_pill=true

[commands]
# Custom overrides (exact rules match first, then {arg} templates; hot-reloads on save)
# Leading "open " / "launch " is optional, so `code here` also matches "open code here".
ssh prod = > ssh root@prod.example.com
google {q} = g {q}
code here = > code "{cwd}"
terminal here = > wt -d "{cwd}"
```

- Changes under **`[commands]`**, Flow Launcher settings/Quick Access Links, `~/.ssh/config`, and tray/**Settings...** toggles apply **live without restarting**.
- Hand-edited top-level keys (such as `flow_launcher_wake_words`, `flow_launcher_hotkey`, `lid_langs`, `threads`) require restarting `tinyasr-dictate.exe`.

## Benchmarks & Resource Footprint

Measured with `cargo test --release -- --nocapture --test-threads=1` (`verify_models_swap_and_ram`) on Windows x64 using a 1-second (`16,000` sample) 16 kHz silent audio clip across 3 separate model packs to verify single-model swapping:

- **Release Binary Size:** `1.83 MiB` (`1,914,880` bytes, stripped, thin LTO)
- **Idle CPU:** `0%` (microphone closed, worker thread blocked on channel)
- **RAM Note:** Every row below is the **total RAM for the entire process combined** (Rust app + Win32 UI + optional `tinylid` + `silero_vad` + active ASR model). Because the previous ASR pack is explicitly dropped (`self.loaded = None`) before loading the next one, **models are never stacked in RAM**.

| Stage | Load Time | 1s Silence Decode | Working Set (Total) | Private RAM (Total) |
| :--- | ---: | ---: | ---: | ---: |
| Baseline (idle, no models loaded) | — | — | 5.4 MiB | 1.2 MiB |
| After `tinylid.bin` + `silero_vad.onnx` | 40.6 ms | — | 14.0 MiB | 9.3 MiB |
| Active: `en-ru-uk.tzf` | 214.6 ms | 2.0 ms | 63.7 MiB | 59.4 MiB |
| Swap to `hi-mr-ur.tzf` | 195.3 ms | 1.9 ms | 68.5 MiB | 64.0 MiB |
| Swap to `ta-te-kn-ml.tzf` | 187.1 ms | 2.0 ms | 67.8 MiB | 62.2 MiB |
| Swap back to `en-ru-uk.tzf` | 189.7 ms | 1.9 ms | 66.8 MiB | 61.2 MiB |

- **Peak measured RAM (3-pack swap test):** **68.5 MiB** Working Set (**64.0 MiB** Private RAM).
- **Single English pack total:** **63.7 MiB** WS / **59.4 MiB** Private (~5 MiB lower without `tinylid.bin`).
- **Minimum audio length:** **150 ms** (`2,400` samples at 16 kHz) — shorter accidental taps are ignored.
- **Memory-leak check (`verify_no_memory_leak`):** Across 10 consecutive cycles of decoding, `Auto (detect)` language ID, and swapping between 3 model packs, RAM stayed flat (**68.1 MiB WS / 62.6 MiB Private** at cycle 2 → **66.6 MiB WS / 61.1 MiB Private** at cycle 10, delta **`-1.49 MiB`**).

## Verifying Releases

Release binaries include `SHA256SUMS.txt` and GitHub build provenance attestations. Verify with the [GitHub CLI](https://cli.github.com/):

```powershell
gh attestation verify tinyasr-dictate-win64.zip -R YouFoundJK/TinyASR-dictationApp
```

## Building from Source

On Windows with MSVC + Windows SDK (or MinGW-w64 via `rust-toolchain.toml`):

```powershell
cargo build --release
cargo test --release -- --nocapture --test-threads=1
```

## License

TinyASR Dictate is licensed under the [MIT License](LICENSE).

- Vendored `tinyasr` (`vendor/tinyasr`) and the Telegram TinyASR model weights remain under the **Apache License 2.0** (see `vendor/tinyasr/LICENSE`).
- Silero VAD (`silero_vad.onnx`) is licensed under the **MIT License**.
