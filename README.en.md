<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/banner-dark-en.png">
  <img src="docs/media/banner-light-en.png" width="100%" alt="默契 Moqi: dictation that gets you. Mandarin, English, and everything in between. Your voice is recognized on your Mac and never uploaded.">
</picture>

<br>

<p align="center">
  <a href="https://github.com/DDChen666/moqi-voice-typing/releases/latest"><img src="docs/media/download-en.png" width="300" alt="Download for macOS"></a>
  <a href="https://github.com/DDChen666/moqi-voice-typing/releases/latest"><img src="docs/media/download-windows-en.png" width="300" alt="Download for Windows"></a>
</p>

<p align="center">
  <a href="docs/安裝教學-Mac.md"><b>Install guide (Mac)</b></a> &nbsp;·&nbsp;
  <a href="docs/安裝教學-Windows.md"><b>Install guide (Windows)</b></a> &nbsp;·&nbsp;
  <a href="docs/使用指南.md"><b>Usage</b></a> &nbsp;·&nbsp;
  <a href="docs/隱私.md"><b>Privacy</b></a> &nbsp;·&nbsp;
  <a href="docs/評測.md"><b>Benchmarks</b></a> &nbsp;·&nbsp;
  <a href="CHANGELOG.md"><b>Changelog</b></a> &nbsp;·&nbsp;
  <a href="README.md"><b>繁體中文</b></a>
</p>

<p align="center">
  <img alt="Version: 1.3.1 (Mac, Windows)" src="https://img.shields.io/badge/version-1.3.1%20%C2%B7%20Mac%20%C2%B7%20Windows-0a84ff?style=flat-square">
  <img alt="macOS 15+" src="https://img.shields.io/badge/macOS-15%2B-1d1d1f?style=flat-square&logo=apple&logoColor=white">
  <img alt="Apple silicon" src="https://img.shields.io/badge/Apple-silicon-1d1d1f?style=flat-square">
  <img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4?style=flat-square">
  <img alt="Voice stays on device" src="https://img.shields.io/badge/voice-on--device-34c759?style=flat-square">
  <img alt="MIT" src="https://img.shields.io/badge/license-MIT-8e8e93?style=flat-square">
</p>

<br>

https://github.com/user-attachments/assets/d8b08c03-3a8e-45ee-86c3-d20c30ad6946

<br>

Hold the right Option key (right Alt on Windows), speak, let go — the text appears at your cursor. Moqi is built for people who **switch between Mandarin and English mid-sentence**. Speech is recognized entirely on your computer; sending the text to an AI for clean-up is up to you.

<br>

<img src="docs/media/feature-mixed.png" width="100%" alt="Code-switching that just works: fillers removed, PR, description and breaking changes kept in English">

**English stays English, fillers disappear.** 「幫我把這個 PR 的 description 改短一點」 is neither translated into Chinese nor flipped into English. The speech model was chosen by testing 8 on-device models on 30 real mixed-language recordings.

<br>

<img src="docs/media/feature-context.png" width="100%" alt="It knows where you're typing: chat, instructions to AI, and notes each get their own format">

**Adapts to the app.** Casual in chat apps — no trailing period, no accidental send. Every command and file name intact in Claude Code and terminals. Spoken lists become bullet points in Notes. The app is identified on your Mac; only a label such as "chat" is sent.

<br>

<img src="docs/media/feature-speed.png" width="100%" alt="1.80 seconds after release; 4.3 seconds without transcribing while you talk">

**Transcribes while you talk.** Every pause lets Moqi recognize what you've said so far. After 30+ seconds of dictation, cleaned-up text lands a median 1.8 s after you let go (real-world usage, AI clean-up included).

<br>

<img src="docs/media/feature-privacy.png" width="100%" alt="Recognition stays on your Mac; the privacy card shows 0 seconds of audio uploaded">

**Your voice never leaves your computer.** No account, no analytics. Updates ask before installing, and the check can be turned off. The API key lives in the macOS Keychain or the Windows Credential Manager. In Raw mode, not even text is sent.

<br>

<img src="docs/media/feature-history.png" width="100%" alt="Every request is on record: history shows what was sent and what wasn't">

**See exactly what was sent, every time.** History keeps the raw transcript, the recording and a list of what left your Mac. Paste again with one click; switch windows mid-sentence and Moqi copies instead of pasting in the wrong place.

<br>

## Get started

**Mac**

1. [Download](https://github.com/DDChen666/moqi-voice-typing/releases/latest) `Moqi_1.3.1_aarch64.dmg` and drag Moqi into Applications. If you have 1.0.0, install this over it (1.0.0 has no updater); settings and history are kept.
2. The first launch is blocked because Moqi isn't signed with a paid Apple Developer ID. Open **System Settings → Privacy & Security** and click **Open Anyway**. If macOS says the app "is damaged", run `xattr -dr com.apple.quarantine /Applications/Moqi.app` in Terminal.
3. Follow the three setup steps: allow permissions, press Continue (Raw is already selected: free, no account), and try a sentence.

Requires an M1 or later Mac with macOS 15 or later.

**Windows**

1. [Download](https://github.com/DDChen666/moqi-voice-typing/releases/latest) `Moqi_1.3.1_x64-setup.exe` and open it.
2. Windows shows a blue "Windows protected your PC" screen because Moqi has no paid code-signing certificate: click **More info**, then **Run anyway**.
3. Follow the installer, then the three setup steps.

Requires Windows 10 or 11 (64-bit) and runs on any PC: with a dedicated graphics card of 4 GB or more it uses the most accurate speech model (about 1.5 GB); without one, Moqi switches by itself to a small model that is fast on the CPU (about 150 MB), with somewhat more mistakes, English terms especially. The interface is available in Traditional Chinese and English.

|                        | What it does                                                    | Needs                                                                                     |
| ---------------------- | --------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| **Raw**                | Punctuation, Traditional Chinese, your dictionary               | Nothing — fully on-device                                                                 |
| **Tidy** (recommended) | Removes fillers and false starts, turns spoken lists into lists | An API key for the clean-up service (DeepSeek by default; any OpenAI-compatible endpoint) |
| **Polish**             | Rewrites into written prose                                     | Same                                                                                      |

Hold right ⌥ Option (right Alt on Windows) to dictate, double-tap for hands-free, Esc to cancel.

## Roadmap

- [x] **Learns your words** — fix a misheard word once and Moqi gets it right next time; rewordings and common words take two fixes. The dictionary also guides recognition: English terms correct 71% → 82% (Windows 1.2.0; the Mac follows).
- [x] **Windows** (1.1.0)
- [x] **On-device clean-up** with a small local language model, so not even text leaves your computer (1.1.0, through Ollama or LM Studio).
- [ ] **Learns your typing habits** (spaces vs. line breaks, punctuation), off by default.

## Contributing

Bug reports, "what I said vs. what Moqi wrote" examples and pull requests are welcome, in English or Chinese. See [CONTRIBUTING.md](CONTRIBUTING.md), [BUILD.md](BUILD.md) and the [architecture notes](docs/架構.md).

## Credits

Moqi is built on [Handy](https://github.com/cjpais/Handy) (hotkeys, overlay, recording and transcription — see [FORK.md](FORK.md)), [Qwen3-ASR](https://github.com/QwenLM/Qwen3-ASR), [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp), [Silero VAD](https://github.com/snakers4/silero-vad), [OpenCC](https://github.com/BYVoid/OpenCC) and [Tauri](https://tauri.app/).

<br>

<p align="center">
  <img src="yuyin/brand/app-icon-1024.png" width="64" alt=""><br>
  <sub>默契 Moqi · <a href="LICENSE">MIT License</a></sub>
</p>
