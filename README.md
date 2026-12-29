<p align="center">
  <img src="assets/brand/readme-hero.svg" alt="ExplorerVision — Native Windows 10 / 11 Explorer Extension in Rust" width="880" />
</p>

<p align="center">
  <a href="https://github.com/Jent12312/ExplorerVision/releases/latest"><img src="https://img.shields.io/github/v/release/Jent12312/ExplorerVision?style=flat-square&color=7C3AED&label=Version" alt="Version 2.4.1" /></a>
  <a href="https://github.com/Jent12312/ExplorerVision/actions/workflows/ci.yml"><img src="https://github.com/Jent12312/ExplorerVision/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/Jent12312/ExplorerVision/releases"><img src="https://img.shields.io/github/downloads/Jent12312/ExplorerVision/total?style=flat-square&color=7C3AED&label=Downloads" alt="Downloads" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-2021-DEA584?style=flat-square&logo=rust" alt="Rust 2021" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/UI-Slint%20Fluent-8B5CF6?style=flat-square" alt="Slint UI" /></a>
  <a href="https://microsoft.com/windows"><img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-6D28D9?style=flat-square" alt="Windows 10/11 x64" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPLv3%20%2F%20Commercial-10B981?style=flat-square" alt="Dual License: GPLv3 / Commercial" /></a>
</p>

<p align="center">
  <strong>English</strong>
  &nbsp;·&nbsp;
  <a href="README.ru.md">Русский</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/releases/download/v2.4.1/ExplorerVision_Setup_v2.4.1.exe">Download Installer (v2.4.1)</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">Changelog</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/discussions">Discussions</a>
  &nbsp;·&nbsp;
  <a href="https://boosty.to/jents">Support (Boosty)</a>
  &nbsp;·&nbsp;
  <a href="#build-from-source">Build from Source</a>
</p>

# ExplorerVision

**ExplorerVision** adds folder colors, file and folder tags, folder sizes in the **Size** column, and Spacebar previews to File Explorer on Windows 10 and 11 x64. You can also customize the appearance of Explorer and the taskbar independently.

![File Explorer with textured glass](docs/screenshots/explorer-glass.png)

## What's new in 2.4.1

- **Idle memory & performance overhaul:** unified process-wide D3D11/D2D1/DComp graphics context with idle `IDXGIDevice3::Trim`, shared 512×512 noise tile, 9-slice window rim, bounded GDI scratch buffers, event-driven FX shared memory, bounded 4-worker IPC pool, and zero steady-state background polling.
- **Rounded corners for Start and Search:** hardware anti-aliased `Windows.UI.Composition` clipping synchronized with the global corner radius in **Glass & Optics**.
- **Size column right after Name:** moves `System.Size` to the 2nd column across all 10 Explorer folder templates (default-checked in the installer, toggleable in **Folder Sizes** with a confirmed **Apply to open folders** action).
- **Multi-monitor desktop fix:** per-monitor wallpapers (`CachedFiles` / `TranscodedImageCache_*` + live `WorkerW` support) and 1:1 `#147` desktop icon alignment across mixed DPI and negative monitor coordinates. [All changes since v2.4.0](CHANGELOG.md)

> Start/Search glass effects were tested on Windows 10 22H2 (`StartMenuExperienceHost.exe`, `SearchApp.exe`, `SearchUI.exe`). The `SearchHost.exe` variant is currently unsupported.

## Installation & Upgrade

1. Download [ExplorerVision_Setup_v2.4.1.exe](https://github.com/Jent12312/ExplorerVision/releases/download/v2.4.1/ExplorerVision_Setup_v2.4.1.exe). The [release page](https://github.com/Jent12312/ExplorerVision/releases/tag/v2.4.1) includes `SHA256SUMS.txt` for verification.
2. Finish any file transfers before restarting Explorer. Run the installer over your existing version to keep your tags and preferences.
3. Leave the folder view reset option unchecked to preserve custom columns and sorting. If Start or Search still uses the previous version, sign out of Windows and back in.
4. Click the ExplorerVision tray icon to open settings. Check for updates under **System**.

The per-user installer uses `%LOCALAPPDATA%\Programs\ExplorerTags` for binaries and `%APPDATA%\ExplorerTags` for data. These paths retain the original ExplorerTags name for compatibility.

## First steps

| Goal | How |
|---|---|
| Find related work | Assign tags from the context menu. Group by the **Tags** column in Explorer or search the **Objects** tab in the tray app. |
| Highlight a folder | Open **Customize folder** and pick an icon, choose a color or enter a HEX value. Folder tags use `desktop.ini`, file tags use NTFS alternate data streams. |
| Find large folders | Enable folder sizes and choose a disk usage profile. ExplorerVision uses Everything when available and a cached directory scan otherwise. |
| Customize the taskbar | Use one profile or choose separate settings for the desktop, regular windows, maximized windows, and Start or Search. |
| Turn off glass immediately | Press **Ctrl + Alt + Shift + G**. |

## QuickLook previews

Select a file or folder in Explorer or on the desktop and press **Space**. Press **Space** again or **Esc** to close. Rich previews use WebView2. Some image formats require Windows codecs.

<details>
<summary>Formats and controls</summary>

| Category | Supported Formats & Capabilities |
|---|---|
| **Code & Text** | Selectable syntax-highlighted code via WebView2, line search (`Ctrl+F`), UTF-16 LE/BE, UTF-8, CP_ACP, **500 lines/page pagination** |
| **Markdown** | GitHub-styled Markdown rendering with strict CSP and local asset map |
| **Tables** | **CSV / TSV / XLSX** with auto-detected delimiters, sortable & copyable WebView2 grid, **200 rows/page pagination** |
| **PDF** | Native Chromium PDF inside WebView2 with hidden top toolbar (`#toolbar=0&navpanes=0&view=FitH`) |
| **3D Models** | Offline **WebGL2 3D viewer** for `.obj`, `.stl`, and `.glb` |
| **Audio & Video** | Custom studio media player with autoplay, `−5s / +5s` seek, scrubber, saved volume, `0.5x–2x` speed, repeat, and fullscreen |
| **Images & RAW** | Standard formats (`100% / Fit`), **SVG** via `resvg`, **HEIC, HEIF, AVIF, TIFF, JXR, DDS**, and **RAW** (`.dng`, `.cr2`, `.nef`, `.arw`, `.orf`, `.rw2`) via Windows WIC |
| **Office & Archives** | `.docx` / `.doc`, `.pptx` / `.ppt` (instant text view), `.odt` / `.ods`, `.zip` (with CP866/OEM Cyrillic filename decoding), and folders (live size calculation) |

</details>

## Screenshots

<details>
<summary>Folder colors and tags</summary>

![Folder sizes and groups](docs/screenshots/explorer-folder-sizes.png)

![Folder icons and tags](docs/screenshots/folder-customizer.png)

![Color picker](docs/screenshots/folder-customizer-color.png)

</details>

<details>
<summary>Settings</summary>

![Glass settings](docs/screenshots/tray-glass.png)

![Tagged objects](docs/screenshots/tray-folders.png)

![Folder size settings](docs/screenshots/tray-explorer-fx.png)

![System settings](docs/screenshots/tray-system.png)

</details>

<details>
<summary>QuickLook</summary>

![Code](docs/screenshots/quicklook-code.png)

![Tables](docs/screenshots/quicklook-table.png)

![Markdown](docs/screenshots/quicklook-markdown.png)

![3D models](docs/screenshots/quicklook-3d.png)

</details>

## Build from Source

On Windows x64, install stable Rust with the `x86_64-pc-windows-msvc` target, Visual Studio Build Tools with C++ support, and the Windows SDK.

```powershell
git clone https://github.com/Jent12312/ExplorerVision.git
cd ExplorerVision
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked
cargo build --release --workspace --locked
```

The `target\release\` directory contains the shell extension `ExplorerTags.dll`, the Start and Search module `ExplorerGlassUwp.dll`, the tag editor `ExplorerTagsUI.exe`, and the tray app `explorer-tags-tray.exe`. Use the packaged release for installation.

[Contributing](CONTRIBUTING.md) · [Report a vulnerability](SECURITY.md)

## Support Development

If ExplorerVision saves you time, you can support the project:

* **Boosty (cards):** https://boosty.to/jents
* **USDT (TRC-20):** `TPGK1k7qynFsgck4t8J3LYANtAiEeJMYoE`
* **TON / USDT (TON):** `UQDaFAFwj2_4iEk9Vu7TL1cHSr4YaapMf3CKhm6Yn0OkM7It`

---

## License

**ExplorerVision** is dual-licensed:
* **Open-Source:** [GNU GPLv3](LICENSE) — free for personal use and GPLv3-compatible open-source projects.
* **Commercial:** [LICENSE-COMMERCIAL.md](LICENSE-COMMERCIAL.md) — required for proprietary / closed-source commercial integration. Contact: `atabek12312@gmail.com` / Telegram [@Atabek12312](https://t.me/Atabek12312).
