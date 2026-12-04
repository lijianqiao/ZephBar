<div align="center">
  <img src="assets/zephbar.svg" width="112" height="112" alt="ZephBar Logo" />
  <h1>ZephBar (闪念)</h1>
  <p><strong>Lightweight, zero-latency, pure-native Liquid Glass &amp; Dynamic Island launcher for Windows.</strong></p>

  <p>
    <a href="https://github.com/lijianqiao/ZephBar/releases"><img src="https://img.shields.io/github/v/release/lijianqiao/ZephBar?style=flat-square&color=1A6CF5" alt="Latest Release" /></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0EA5E9?style=flat-square" alt="Platform" />
    <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20Win32%20%2F%20Direct2D-1D4ED8?style=flat-square" alt="Built with Rust" />
    <img src="https://img.shields.io/badge/binary-~2.5%20MB-18B86C?style=flat-square" alt="Binary Size" />
    <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-64748B?style=flat-square" alt="MIT License" /></a>
  </p>

  <p>
    <strong>English</strong> · <a href="./README_zh.md">简体中文</a>
  </p>
</div>

---

## Overview

**ZephBar** (*Zephyr* + *Bar*) is built directly on **Rust + Win32 / DirectComposition / Direct2D** — with **zero Electron, zero WebView2, and zero external runtimes**.

Press `Alt + Space` anywhere on Windows to open a Liquid Glass Dynamic Island at the top center of your active monitor: launch apps, search millions of files, calculate & convert, translate or OCR screenshots, recall clipboard history, convert formats, run hidden scripts, and capture quick notes.

| Metric | Measured |
| :--- | :--- |
| **Release Binary Size (`ZephBar.exe`)** | **~2.5 MB** (single self-contained executable) |
| **Idle Memory (Private Working Set)** | **≤ 17 MB** |
| **Idle CPU Usage** | **0.0%** (timers stopped when hidden, blocked on `GetMessageW`) |
| **Wake-to-First-Frame Latency** | **≤ 16 ms** (Per-Monitor DPI V2 aware) |
| **~3M-File Local Index Search** | **10–12 ms** (SIMD + multi-core parallel scan + `mmap`) |

---

## Key Features

- **Native Liquid Glass UI**: Windows 11 real-time backdrop blur & damped spring motion (graceful Win10 fallback), native IMM32 IME cursor tracking, and click-through toast pills that never steal focus.
- **Instant App Launcher & Full-Disk Search**: Pinyin initials/full-Pinyin matching with Frecency ranking; 3-tier file search (optional `ZephIndexSvc` / Everything bridge / non-admin built-in index) with boolean, wildcard, regex, metadata, and `content:` queries.
- **Live Calculator, Translation & Screenshot OCR**: Expressions, fullwidth operators, radix/unit/currency conversions; offline dictionary + free/custom-LLM online translation, plus instant `Ctrl + V` screenshot OCR & translate (`/ocr`).
- **Privacy-First Clipboard & Quick Note**: Tracks text, color swatches, file paths, and image thumbnails while automatically skipping password managers; type `n ` to append timestamped notes to `Inbox.txt` (or `.md`).
- **Offline Format Converter & Built-In Toolkit**: Offline image / PDF / Office conversion (`/conv`), custom `/` shortcuts & hidden script runner (`scripts/`), window switcher (`/w`), port lookup & kill (`/port`), Dynamic Island timer (`/timer`), and dev/system commands.
- **Customizable & Fullscreen DND**: 4-tab native Settings Center (click-to-record hotkeys, interactive syntax reference, SHA-256 verified auto-update) and automatic fullscreen game/video Do-Not-Disturb.

---

## Installation

Download the latest release from [**GitHub Releases**](https://github.com/lijianqiao/ZephBar/releases):

| Package | Best For | Details |
| :--- | :--- | :--- |
| **`ZephBar-vX.Y.Z-windows-x64-setup.exe`** | Standard install (recommended) | Non-admin user-level installer with shortcuts, optional autostart, and clean uninstaller. |
| **`ZephBar-vX.Y.Z-windows-x64-portable.zip`** | Portable / USB | Extract and run. Includes a `portable` sentinel file so all data stays inside `./data/`. |

Optionally verify downloads against `SHA256SUMS.txt`:

```powershell
Get-FileHash .\ZephBar-vX.Y.Z-windows-x64-setup.exe -Algorithm SHA256
```

---

## Shortcuts & Prefixes

| Shortcut / Prefix | Action |
| :--- | :--- |
| `Alt + Space` | Toggle ZephBar on the active monitor *(customizable in Settings)* |
| `Ctrl + Shift + V` | Open Clipboard History directly *(customizable in Settings)* |
| `Ctrl + ,` / Top-Right Gear | Open Settings Center (General · Shortcuts · Search Syntax · Engines) |
| `Ctrl + 1` ~ `Ctrl + 5` | Switch modes: **Search · Calc · Translate · Commands · Quick Note** |
| `Ctrl + V` | Paste text, or OCR & translate when clipboard holds a screenshot |
| `Tab` / `Ctrl + Enter` | Open secondary actions (Reveal, Copy Path, Convert, Pin, etc.) or autocomplete `/` commands |
| `Esc` | Layered exit back to hidden |
| `/` | Open interactive Slash Command menu (`/f`, `/dir`, `/tr`, `/ocr`, `/conv`, `/timer`, `/w`, `/port`, `/add`, etc.) |
| `=` / `tr ` / `f ` / `cc ` / `n ` | Fast mode prefixes (fully compatible alongside `/` commands) |

### Structured File Query Syntax

*Also interactive inside Settings → Search Syntax:*

| Category | Examples | Notes |
| :--- | :--- | :--- |
| **Boolean & Grouping** | `rust cargo` · `*.rs \| *.toml` · `!target` · `"my doc"` · `(a \| b)` | Space = AND, `\|` = OR, `!` = NOT, quotes for phrases |
| **Wildcards & Regex** | `report_*.pdf` · `log_??.txt` · `regex:^report_\d{4}` | `*` any chars, `?` single char, `regex:` pattern |
| **Type Macros** | `doc:` · `img:` · `video:` · `audio:` · `zip:` · `exe:` · `folder:` | Built-in extension groups |
| **Metadata & Content** | `dm:today` · `dc:last7days` · `size:>100mb` · `empty:` · `path:` · `ext:rs;py` · `content:` | Filter by time, size, path, extension, or file text |
| **Modifiers & Pinyin** | `case:README` · `ww:main` · `pinyin:sn` / `pinyin:shannian` | Case-sensitive, whole-word, and Chinese Pinyin matching |

---

## Custom Scripts

Drop `.ps1`, `.bat`, `.cmd`, `.py`, or `.exe` files into `%APPDATA%\ZephBar\scripts\` (`data/user/scripts/` in portable mode) with optional header tags in the first 20 lines (`#`, `REM`, `::`, or `//`):

```powershell
# @zeph.title Flush DNS & Show IP
# @zeph.mode inline
# @zeph.args false
# @zeph.confirm false
ipconfig /flushdns
ipconfig | Select-String "IPv4"
```

---

## Data Directories & Privacy

| Type | Default Path | Contents |
| :--- | :--- | :--- |
| **User Data (Sync-Friendly)** | `%APPDATA%\ZephBar\` | `config.toml`, `scripts/`, `Inbox.txt` / `.md` |
| **Local Cache & Index** | `%LOCALAPPDATA%\ZephBar\` | `.zidx` index, clipboard DB & images, offline dict, logs |

- Both directories can be migrated safely in Settings without deleting old files.
- Online translation API keys are stored encrypted in **Windows Credential Manager (DPAPI)** and automatically redacted in logs.

---

## Building from Source

Requires Windows 10/11 x64, Rust stable (`edition = "2024"`), and MSVC Build Tools / Windows SDK.

```powershell
cargo test --release
cargo build --release
```

---

## License

Licensed under the [MIT License](./LICENSE).
