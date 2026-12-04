<div align="center">
  <img src="assets/zephbar.svg" width="112" height="112" alt="ZephBar Logo" />
  <h1>ZephBar (闪念)</h1>
  <p><strong>Ultra-lightweight, zero-latency, pure-native Liquid Glass &amp; Dynamic Island launcher for Windows.</strong></p>

  <p>
    <a href="https://github.com/lijianqiao/ZephBar/releases"><img src="https://img.shields.io/github/v/release/lijianqiao/ZephBar?style=flat-square&color=1A6CF5" alt="Latest Release" /></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0EA5E9?style=flat-square" alt="Platform" />
    <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20Win32%20%2F%20Direct2D-1D4ED8?style=flat-square" alt="Built with Rust" />
    <img src="https://img.shields.io/badge/binary-~2.0%20MB-18B86C?style=flat-square" alt="Binary Size" />
    <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-64748B?style=flat-square" alt="MIT License" /></a>
  </p>

  <p>
    <strong>English</strong> · <a href="./README_zh.md">简体中文</a>
  </p>
</div>

---

## Overview

**ZephBar** (*Zephyr* + *Bar*) is a fast, distraction-free command bar built directly on **Rust** and **`windows-rs`** (Win32, DirectComposition, Direct2D, DirectWrite, IMM32, WIC, WinHTTP) — with **zero Electron, zero WebView2, and zero heavy GUI runtimes**.

Press `Alt + Space` anywhere on Windows to expand a translucent Liquid Glass Dynamic Island from the top center of your active monitor, launch apps, search millions of files in milliseconds, evaluate math & conversions, translate text, recall clipboard history, run hidden scripts, or jot down quick Markdown notes.

### Performance Targets & Real-World Benchmarks

| Metric | Target / Measured |
| :--- | :--- |
| **Release Binary Size (`ZephBar.exe`)** | **~2.0 MB** (single self-contained executable) |
| **Idle Memory (Private Working Set)** | **≤ 12 MB** |
| **Idle CPU Usage** | **0.0%** (100% blocked on `GetMessageW`, timers stopped when hidden) |
| **Wake-to-First-Frame Latency** | **≤ 16 ms** (single 60Hz frame, Per-Monitor DPI V2 aware) |
| **~3M-File Local `.zidx` Search** | **10–12 ms** (`memchr` SIMD + 4-core parallel chunked scan + `mmap`) |

---

## Key Features

- **Native Liquid Glass & Dynamic Island UI**
  - Windows 11 (`22000+`): real-time `HostBackdropBrush` + custom Direct2D `GaussianBlur` + 1px specular glass border + 60/120Hz critically-damped spring animations.
  - Windows 10 (`1903+`): clean translucent fallback with crisp ClearType text and smooth springs.
  - Native **IMM32 IME support** so Chinese / CJK candidate popups follow the exact cursor coordinates.
  - Click-through Dynamic Island toast pills (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`) that never steal focus.
- **3-Tier Full-Disk File Search + Structured Query Parser**
  1. **Optional `ZephIndexSvc` Read-Only USN Service**: NTFS MFT / USN Journal in-memory flat index via ACL-restricted named pipe (`\\.\pipe\ZephIndexSvc`) — zero network, zero UI, zero script access.
  2. **Everything IPC Bridge**: automatically queries running Everything 1.5a / 1.4 instances with zero duplicate memory, gracefully falling back if UIPI blocks elevated instances.
  3. **Built-in Non-Admin Local Index (`file_index.zidx` v2)**: multi-threaded `FindFirstFileExW` + `ReadDirectoryChangesW` incremental delta + read-only `mmap` + `memchr` SIMD + 4-core parallel search with inline `mtime` / `ctime` / `file_size` metadata.
  4. **6 Structured Query Capabilities & Cost-Based Reordering**: supports boolean logic & grouping (space `AND` / `|` `OR` / `!` `NOT` / `"..."` / `<...>` / `(...)`), `*`/`?` wildcards & `regex:`, preset macros (`doc:`, `img:`/`image:`, `video:`, `audio:`, `zip:`, `exe:`, `folder:`), metadata & content filters (`dm:`, `dc:`, `size:`, `empty:`, `path:`, `ext:rs;py`, `content:`), stackable match modifiers (`case:`, `ww:`, `pinyin:` for Chinese initials & full Pinyin), and automatic AST cost-based reordering (`in-memory metadata/macros → filename/pinyin → path → disk content:`).
- **Instant App Launcher**
  - Indexes Start Menu / Desktop `.lnk` shortcuts, `PATH` executables, and Microsoft Store / UWP apps (`shell:AppsFolder`), with Pinyin initials (`wx` → 微信, `vsc` → Visual Studio Code) and SQLite **Frecency** ranking.
- **Real-Time Calculator & Unit/Currency Converter**
  - Handles standard expressions, trailing `=` / `＝`, fullwidth operators (`＋ － × ÷ （ ）`), radix literals (`0xff + 1`), multi-base output in Calc mode, unit conversions (`1024 mb to gb`, `100 px to rem`), and cached currency exchange rates (`72 usd to cny`).
- **Dual-Mode Offline & Online Translation**
  - **Offline Dictionary**: external `mmap` `ZDCT` dictionary for 0 ms word lookup.
  - **Dual-Track Online Translation & Screenshot OCR Translation**: works out-of-the-box via free public translation (MyMemory) with zero key required, or automatically switches to your custom OpenAI-compatible LLM / DeepL endpoint (API keys stored exclusively in **Windows Credential Manager**). Powered by Windows' built-in **`Windows.Media.Ocr`**, paste any screenshot (`Ctrl + V`) or invoke within 10s of screenshotting to extract text (`/ocr`) and translate offline-to-online instantly.
- **Slash Command Dropdown (`/`) & Custom Shortcuts**
  - Type `/` to open a searchable command menu with clear names and descriptions, plus `/add` to bind your own custom `/` commands (websites, `{q}` search templates with automatic root-homepage fallback, or local folders/apps) and automatic web search fallback when no local file matches.
- **4-Tab Settings Center, Click-to-Record Hotkeys & Verified Auto-Update**
  - Click the top-right gear icon in the search bar (or press `Ctrl + ,`) to manage **General**, **Shortcuts**, **Search Syntax** (interactive reference with one-click example prefill), and **Engines** (`Ctrl + 1~4` to switch tabs).
  - Includes **Check for Updates** and **Auto-Update** toggles powered by native `WinHTTP` streaming downloads with mandatory `SHA256SUMS.txt` integrity verification before one-click upgrade.
- **Privacy-First Clipboard History & Plain-Text Quick Note**
  - Zero-polling `WM_CLIPBOARDUPDATE` listener supporting text, hex colors (with live color swatches), file paths, and WIC-compressed image thumbnails.
  - Automatically skips password managers (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, `Clipboard Viewer Ignore`) and configurable app blacklists.
  - **Quick Note**: press `n ` or pick the Quick Note pill to append timestamped thoughts straight to `Inbox.txt` (opens instantly in Notepad; seamlessly supports `.md` if pointed to an Obsidian vault or switched in Settings).
- **Native Offline Format Converter (`/conv`)**
  - Copy images, PDFs, or Office documents in Explorer and press your hotkey (or `/conv`, or `Tab` on any searched file): convert `PNG ↔ JPG ↔ BMP ↔ ICO`, merge single/multiple images into a pure-Rust PDF, export PDF pages to 2× PNG/JPG via native **`Windows.Data.Pdf`**, or silently export `Word / Excel / PPT → PDF` (and `PDF → Word`) via your locally installed Microsoft Office / WPS — never overwriting original files.
- **System Controls, Dynamic Island Timer & Dev Toolkit**
  - Built-in `/lock`, `/sleep`, `/mute`, `/ip`, `/hosts`, `/env`, `/trash`, `/shutdown`, `/restart` (high-risk actions require confirmation); `/timer 15m Tea` Dynamic Island countdown alerts; `/w` instant open-window switcher; `/port 8080` (or `:8080`) port-owner lookup & kill; plus timestamp conversion (`now` / 10- or 13-digit epochs), `/uuid`, `/pwd`, `/json`, Base64, and URL codecs.
- **Hidden Custom Script Runner**
  - Drop `.ps1`, `.bat`, `.cmd`, `.py`, or `.exe` files into `scripts/` — runs without flashing console windows (`CREATE_NO_WINDOW`), supports UTF-8 with automatic GBK/CP936 fallback, Job Object timeout cleanup, and inline output preview.
- **Fullscreen Do-Not-Disturb**
  - Automatically suspends hotkeys and persistent pills during fullscreen games or videos (per-active-monitor, dual-monitor friendly) with configurable whitelist support.

---

## Installation

Download the latest release from [**GitHub Releases**](https://github.com/lijianqiao/ZephBar/releases):

| Package | Best For | Details |
| :--- | :--- | :--- |
| **`ZephBar-vX.Y.Z-windows-x64-setup.exe`** | Standard install (recommended) | Non-admin user-level installer (no UAC needed), Start Menu / Desktop shortcuts, optional autostart, clean uninstaller. |
| **`ZephBar-vX.Y.Z-windows-x64-portable.zip`** | USB / green portable use | Extract anywhere and run `ZephBar.exe`. Includes an empty `portable` sentinel file so all config, index, and DB stay in `./data/`. |

Verify downloads against the attached `SHA256SUMS.txt`:

```powershell
Get-FileHash .\ZephBar-v0.1.0-windows-x64-setup.exe -Algorithm SHA256
```

---

## Shortcuts & Mode Prefixes

| Shortcut / Prefix | Action |
| :--- | :--- |
| `Alt + Space` | Toggle ZephBar on the monitor under your cursor *(customizable in Settings)* |
| `Ctrl + Shift + V` | Open Clipboard History directly *(customizable in Settings)* |
| `Ctrl + ,` / Top-Right Gear | Open the 4-Tab Settings Center (General / Shortcuts / Search Syntax / Engines, `Ctrl + 1~4`) |
| `Ctrl + 1` ~ `Ctrl + 5` | Switch Mode Bar tabs: **Search · Calc · Translate · Commands · Quick Note** |
| `Ctrl + C / X / V` | Copy / cut / paste text — or paste a screenshot (`Ctrl + V`) to OCR & translate |
| `←` / `→` (empty input) | Cycle through the 5 Mode Bar tabs (or switch Settings tabs) |
| `↑` / `↓` / `PgUp` / `PgDn` / Scroll Wheel | Navigate & scroll results (up to 30 candidates) |
| `Tab` / `Ctrl + Enter` | Open secondary actions (Reveal, Copy Path, Convert Format, Run as Admin, Pin/Preview) or autocomplete `/` commands |
| `Esc` | Layered exit (Cancel Confirm / Sub-menu / Preview / Settings → Main Bar → Hide) |
| `/` | Open interactive Slash Command dropdown (`/f`, `/dir`, `/tr`, `/ocr`, `/conv`, `/timer`, `/w`, `/port`, `/ts`, `/uuid`, `/pwd`, `/json`, `/add`, `/lock`, `/ip`, etc.) |
| `/add <cmd> [title] <url\|path>` | Add a custom `/` command (e.g. `/add bing Bing https://www.bing.com/search?q={q}`) |
| `f ` / `dir ` / `calc ` / `tr ` / `cc ` / `n ` | Classic fast prefixes (fully preserved alongside `/` commands) |

### Structured File Query Syntax (Also Interactive Inside Settings → Search Syntax)

| Capability | Examples | Notes |
| :--- | :--- | :--- |
| **Boolean & Grouping** | `rust cargo` · `*.rs \| *.toml` · `!target` · `"my doc"` · `<a \| b>` / `(a \| b)` | Space = AND, `\|` = OR, `!` = NOT (`!` > AND > `\|`), quotes for phrases |
| **Wildcards & Regex** | `report_*.pdf` · `log_??.txt` · `regex:^report_\d{4}` | `*` any chars, `?` single char, linear-time `regex:` |
| **Preset Macros** | `doc:` · `img:` / `image:` · `video:` · `audio:` · `zip:` · `exe:` · `folder:` | Built-in extension groups without manual lists |
| **Metadata & Content** | `dm:today` / `dc:last7days` / `dm:2026-11-01..2026-12-01` · `size:>100mb` / `10mb..50mb` / `empty:` · `path:` · `ext:rs;py` · `content:` | Filter by modified/created time, size, full path, extensions, or file text |
| **Modifiers & Pinyin** | `case:README` · `ww:main` · `pinyin:sn` / `pinyin:shannian` | Stackable case-sensitive, whole-word, and Chinese Pinyin initials/full matching |
| **Cost Reordering** | Automatic AST optimization | In-memory metadata/macros → filename/Pinyin → path → disk `content:` |

---

## Custom Scripts Metadata

Place scripts in `%APPDATA%\ZephBar\scripts\` (or `data/user/scripts/` in portable mode) and declare optional header tags within the first 20 lines (`#`, `REM`, `::`, or `//`):

```powershell
# @zeph.title Flush DNS & Show IP
# @zeph.mode inline
# @zeph.args false
# @zeph.confirm false
ipconfig /flushdns
ipconfig | Select-String "IPv4"
```

---

## Data Directories & Security

ZephBar separates cloud-sync-friendly text assets from high-churn local caches:

| Type | Standard Path | Contents |
| :--- | :--- | :--- |
| **Bootstrap Pointer** | `%APPDATA%\ZephBar\bootstrap.toml` | Custom directory redirection pointers |
| **User Data (Sync-Friendly)** | `%APPDATA%\ZephBar\` | `config.toml`, `scripts/`, `Inbox.txt` *(or `Inbox.md`)* |
| **Local Cache & Index** | `%LOCALAPPDATA%\ZephBar\` | `index/file_index.zidx`, `clipboard/history.db`, `clipboard/images/`, `dict/en_zh.zdict`, `logs/zephbar.log` |

- Both directories can be safely migrated in **Settings** (`settings` → Migrate Directory) without deleting old files.
- Online translation API keys are encrypted via **Windows Credential Manager (DPAPI)** and redacted automatically in diagnostic logs.

---

## Building from Source

### Prerequisites

- Windows 10 (1903+) or Windows 11 (x64)
- [Rust](https://rustup.rs/) stable toolchain (`edition = "2024"`) with MSVC build tools & Windows SDK (`rc.exe` is detected automatically by `build.rs` to embed `assets/zephbar.ico` and PE version metadata)
- *(Optional, for local installer packaging)* [Inno Setup 6](https://jrsoftware.org/isinfo.php)

### Build & Test

```powershell
# Format & strict lint check
cargo fmt --check
cargo clippy --all-targets -- -D warnings

# Run all unit tests
cargo test --release

# Build optimized single-file Release binary (~2.0 MB)
cargo build --release
```

### Automated GitHub Releases

Pushing a semantic version tag automatically runs formatting, Clippy, Release unit tests, compiles `ZephBar.exe` with embedded icons, packages both the Inno Setup installer and portable ZIP, generates `SHA256SUMS.txt`, and publishes a GitHub Release via [`.github/workflows/release.yml`](.github/workflows/release.yml):

```powershell
git tag v0.1.0
git push origin v0.1.0
```

You can also trigger a dry-run build manually from **GitHub → Actions → Release Windows Build → Run workflow** to download build artifacts without publishing a tag.

---

## Project Structure

```text
ZephBar/
├── .github/workflows/release.yml   # Automated Windows CI & GitHub Release pipeline
├── assets/
│   ├── zephbar.svg                 # Source Liquid Glass vector icon
│   ├── zephbar.ico                 # Multi-size Windows icon (16/24/32/48/64/256px)
│   └── zephbar.rc                  # Win32 PE icon & VERSIONINFO resource script
├── installer/
│   └── ZephBar.iss                 # Inno Setup 6 installer script (non-admin default)
├── build.rs                        # Zero-dependency rc.exe resource compiler hook
└── src/
    ├── main.rs                     # Entry dispatch (GUI / --service / service install)
    ├── app.rs                      # Event loop coordinator, Search Worker & bounded IO pool
    ├── core/                       # 100% Safe Rust engines (router, fuzzy, calc, files, translate, scripts)
    ├── ui/                         # Spring physics, layout geometry, input & state machine
    ├── storage/                    # Directory bootstrap, hot-reload TOML, SQLite WAL, redacted logger
    ├── ipc/                        # Length-prefixed binary IPC protocol
    ├── service/                    # Optional read-only ZephIndexSvc (NTFS MFT / USN Journal)
    └── platform/                   # Isolated Win32 / DirectComposition / Direct2D / IMM32 / WIC / WinHTTP layer
```

---

## License

Licensed under the [MIT License](./LICENSE).
