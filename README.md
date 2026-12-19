<p align="center">
  <img src="assets/brand/readme-hero.svg" alt="ExplorerVision — Native Windows 10 / 11 Explorer Extension in Rust" width="880" />
</p>

<p align="center">
  <a href="https://github.com/Jent12312/ExplorerVision/releases/latest"><img src="https://img.shields.io/github/v/release/Jent12312/ExplorerVision?style=flat-square&color=7C3AED&label=Version" alt="Version 2.3.0" /></a>
  <a href="https://github.com/Jent12312/ExplorerVision/actions/workflows/ci.yml"><img src="https://github.com/Jent12312/ExplorerVision/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/Jent12312/ExplorerVision/releases"><img src="https://img.shields.io/github/downloads/Jent12312/ExplorerVision/total?style=flat-square&color=7C3AED&label=Downloads" alt="Downloads" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-2021-DEA584?style=flat-square&logo=rust" alt="Rust 2021" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/UI-Slint%20Fluent-8B5CF6?style=flat-square" alt="Slint UI" /></a>
  <a href="https://microsoft.com/windows"><img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-6D28D9?style=flat-square" alt="Windows 10/11 x64" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPLv3%20%2F%20Commercial-10B981?style=flat-square" alt="Dual License: GPLv3 / Commercial" /></a>
  <img src="https://img.shields.io/badge/Runtime-Zero%20Dependencies-5B21B6?style=flat-square" alt="Zero External Runtime" />
</p>

<p align="center">
  <strong>English</strong>
  &nbsp;·&nbsp;
  <a href="README.ru.md">Русский</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/releases/latest">Download Installer (v2.3.0)</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">Changelog</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/discussions">Discussions</a>
  &nbsp;·&nbsp;
  <a href="https://boosty.to/jents">Support (Boosty)</a>
  &nbsp;·&nbsp;
  <a href="#build-from-source">Build from Source</a>
</p>

**ExplorerVision** *(formerly **ExplorerTags**)* is a native Windows File Explorer extension written in **Rust + Slint + MinHook** that upgrades Windows 10 & 11 Explorer with **DirectComposition textured glass** (for both File Explorer and the Taskbar), **color-coded folders**, **native multi-tags for both folders and any file type**, **live folder sizes** directly inside the **Size** column, **Explorer UI customization**, and an instant **Spacebar QuickLook** previewer powered by WebView2, WebGL2 3D rendering, studio media playback, and pagination.

> [!NOTE]
> **Rebranding Notice:** Starting with **v2.1.0**, **ExplorerTags** was rebranded to **ExplorerVision** (`Jent12312/ExplorerVision`). To guarantee seamless in-place upgrades from v2.0.0 without losing user data or breaking shell integrations, internal crate names, binaries (`ExplorerTags.dll`, `ExplorerTagsUI.exe`, `explorer-tags-tray.exe`), registry keys, and `%APPDATA%\ExplorerTags` remain unchanged.

---

## At a Glance

| Pillar | What It Adds to Windows Explorer |
|---|---|
| **Explorer & Taskbar Glass** | Hardware-accelerated **DirectComposition** textured glass on Windows 10 & 11 (`0–60 px` blur, Blue Noise grain, rounded corners, custom caption overlay, Taskbar glass with 4-state or unified mode) |
| **File & Folder Tags + Colors** | Multi-tags for any file (NTFS ADS) and folder (`desktop.ini`), native **Tags** (`System.Keywords`) & **Project Tag** columns, grouping, sorting, and an 8-layer `.ico` Folder Color Studio |
| **Native Folder Sizes** | Real folder sizes inside the native **Size** column (`bytes / KB / MB / GB / TB`), `< 1 ms` Everything IPC or native Win32 walker with bottom-up cache |
| **Explorer FX** | Zebra-striped list rows (`dui70.dll`), focus-rect removal, and native Explorer shell integration |
| **Spacebar QuickLook** | Instant preview with embedded WebView2, syntax-highlighted code, Markdown, sortable CSV/TSV/XLSX tables, clean PDF, offline 3D (`.obj`/`.stl`/`.glb`), studio media player, and RAW/HEIC/SVG |

<p align="center">
  <img src="docs/screenshots/explorer-glass.png" alt="ExplorerVision DirectComposition textured glass in Windows File Explorer" width="840" />
</p>

<p align="center">
  <img src="docs/screenshots/explorer-folder-sizes.png" alt="Windows Explorer with colored folders, tag grouping, folder sizes, and window transparency" width="840" />
</p>

---

## Installation & Upgrade

1. Download **`ExplorerVision_Setup_v2.3.0.exe`** from [GitHub Releases](https://github.com/Jent12312/ExplorerVision/releases/latest).
2. Run the installer — **no administrator rights required** (installs per-user into `%LOCALAPPDATA%\Programs\ExplorerTags`, data stored in `%APPDATA%\ExplorerTags`).
3. Keep **"Show the Tags column in previously opened folders"** checked if you want Explorer to display the **Tags** column immediately across existing folders.
4. Upgrading from **ExplorerTags v2.0.0** is completely automatic and preserves all your tags, custom icons, and settings.

---

## Key Features

### 1. Native Tags for Files & Folders + Folder Color Studio
* **Any File Type (NTFS Alternate Data Streams):** Right-click any file and assign tags stored safely in `<file>:ExplorerTags` with backup sync in `%APPDATA%\ExplorerTags\registry.json` — **zero modification to file bytes or checksums**.
* **Folders (`desktop.ini` + Icon Studio):** Right-click any folder and choose **«Настроить папку...»** (Customize folder) to set colors, icons, and multi-tags.
* **Native Explorer Integration:** Displays tags in **Project Tag** (`ExplorerTags.ProjectTag`) and **Tags** (`System.Keywords`) columns with grouping, sorting, Details pane (`PreviewDetails` / `FullDetails`), and `InfoTip` tooltips. Merges cleanly with embedded file metadata (`.jpg`, `.docx`, `.mp4`, etc.) without duplicates.
* **Tags Column Enabled by Default:** Registering `ExplorerTags.dll` configures Explorer's standard folder templates (`Generic`, `Documents`, `Downloads`, `Pictures`, `Music`, `Videos`, `StorageProvider*`, `LibraryFolder`) to show `System.Keywords` right after **Size** (cleanly reverted on uninstall).
* **Multi-Tags & Default Colors:** Assign multiple tags per item; picking a tag automatically applies its bound default color to folders.
* **Folder Color Studio (2D HSV / HEX + Violet Icons):** Generates 8-layer `.ico` files (16×16 – 256×256) in memory using a built-in 2D HSV / HEX color studio, 6 signature Violet-family ExplorerVision icons (`Violet`, `Indigo`, `Lavender`, `Magenta`, `Cyan`, `Emerald`), and a classic icon gallery.
* **Rename & Move Protection (NTFS File ID):** Tracks 128-bit `FILE_ID_128` so tag bindings survive folder renames and moves.

<p align="center">
  <table>
    <tr>
      <td align="center" width="50%">
        <img src="docs/screenshots/folder-customizer.png" alt="ExplorerVision folder customizer — signature Violet icons and tags" width="420" /><br />
        <sub><strong>Icon Gallery &amp; Tags</strong> — Signature Violet icons &amp; quick tag chips</sub>
      </td>
      <td align="center" width="50%">
        <img src="docs/screenshots/folder-customizer-color.png" alt="ExplorerVision folder customizer — built-in 2D HSV color studio" width="420" /><br />
        <sub><strong>2D HSV / HEX Color Studio</strong> — Real-time custom folder &amp; symbol tinting</sub>
      </td>
    </tr>
  </table>
</p>

### 2. Native Folder Sizes in the «Size» Column (`System.Size`)
* **Native Display & Auto Units (`bytes / KB / MB / GB / TB`):** In-process hooks in `windows.storage.dll` and `propsys.dll` (`PSFormatForDisplay` / `PSFormatForDisplayAlloc`) render folder sizes directly in the native **Size** column with automatic unit scaling.
* **Accurate Sorting:** Folders sort properly by size both within the folder group and in mixed file+folder sorting mode.
* **Fast Engine, Bottom-Up Cache & Zero Background Storm:**
  * When **Voidtools Everything** is running, folder sizes are fetched via IPC in `< 1 ms`.
  * Without Everything, a native Win32 walker (`FindFirstFileExW` + `FIND_FIRST_EX_LARGE_FETCH`) performs **bottom-up subfolder caching** (up to depth 3) using a dual-lane **Fast Lane / Deep Lane (LIFO)** scheduler.
  * Computed sizes persist to `%APPDATA%\ExplorerTags\folder_sizes.json` and load instantly across Explorer restarts and reboots.
  * A non-elevated `ReadDirectoryChangesW` watcher marks changed paths dirty in memory with zero wasted disk I/O and only recalculates folders you actually view.
* **Disk Load Profiles & Filters:**
  * **Quiet (default, up to ~10% disk):** background thread (`THREAD_MODE_BACKGROUND_BEGIN`) with adaptive batch throttling.
  * **Medium (~35% disk)** and **Fast** profiles — switchable live mid-scan.
  * Toggles for mixed folder/file sorting, network drives, and **system folders (`Windows`, `Program Files`, `ProgramData`)** with a warning.

### 3. Explorer Glass (DirectComposition) & UI Customization (`ExplorerTags.dll`)
An embedded PDB symbol resolver (`pe_symbols.rs` with cached RVAs in `%APPDATA%\ExplorerTags\symbol_offsets.json`), `minhook`, and a custom **DirectComposition** compositor customize Explorer and the Taskbar natively:
* **Textured Glass for Explorer & Taskbar:** Real-time Gaussian blur (`0–60 px`), saturation (`0–200%`), procedural Blue Noise grain (`Fine Sand`, `Coarse Matte`, `Rough Frost`), separate Dark/Light HEX tinting, `1 px` specular rim highlight, DPI-aware rounded corners (`0–24 px`), custom caption overlay (`_ / □ / ❐ / ×`), multi-monitor DPI/display sync, and edge/corner resizing.
* **Taskbar Glass (`Shell_TrayWnd` & `Shell_SecondaryTrayWnd`):** Unified profile by default or optional 4-state adaptive profiles (`Desktop`, `Normal`, `Maximized`, `Start / Search`) with GPU-animated transitions and `SetWindowCompositionAttribute` protection across primary and secondary monitors.
* **Live `< 16 ms` Settings & Safety:** Tune every parameter in real time via shared-memory IPC without restarting Explorer, switch presets, or press **`Ctrl + Alt + Shift + G`** at any time for an instant emergency kill-switch.
* **Zebra Stripes & Clean Focus:** Alternating subtle row highlights (`dui70.dll`) and focus-rect removal in Explorer file lists.

<p align="center">
  <img src="docs/screenshots/tray-glass.png" alt="ExplorerVision DirectComposition Glass settings tab" width="740" />
</p>

<p align="center">
  <img src="docs/screenshots/tray-explorer-fx.png" alt="ExplorerVision Folder Sizes settings tab" width="740" />
</p>

### 4. Spacebar QuickLook Preview (WebView2 + Native Decoders)
Press **Space** on any file or folder in Explorer or on the Desktop (with cloud placeholder protection for OneDrive/iCloud). The header shows an outlined tag badge and page switcher.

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

* **Zero Idle Bloat:** Lazy STA WebView2 initialization automatically unloads `msedgewebview2.exe` after 180s idle, with seamless Slint fallback if WebView2 Runtime is unavailable, backed by an async STA worker and LRU preview cache.

<p align="center">
  <table>
    <tr>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-code.png" alt="QuickLook WebView2 syntax-highlighted code preview with tag badge" width="420" /><br />
        <sub><strong>Code Preview</strong> — Selectable syntax highlighting &amp; tag badge</sub>
      </td>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-3d.png" alt="QuickLook offline WebGL2 3D viewer for OBJ, STL, and GLB" width="420" /><br />
        <sub><strong>Offline WebGL2 3D Viewer</strong> — <code>.obj</code>, <code>.stl</code>, <code>.glb</code></sub>
      </td>
    </tr>
    <tr>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-table.png" alt="QuickLook sortable and copyable CSV/TSV/XLSX table preview" width="420" /><br />
        <sub><strong>Sortable Tables</strong> — CSV / TSV / XLSX with click-to-copy</sub>
      </td>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-markdown.png" alt="QuickLook GitHub-styled Markdown preview" width="420" /><br />
        <sub><strong>GitHub-Styled Markdown</strong> — Preview &amp; source toggle</sub>
      </td>
    </tr>
  </table>
</p>

### 5. System Tray Assistant (`explorer-tags-tray`)
* **Optical Studio UI** with a collapsible sidebar: browse all tagged **Objects** (filter by `All / Folders / Files`, search by name/tag, view live folder sizes) with automatic disk-to-registry tag reconciliation.
* Manage the **Tags** dictionary, **Glass & Optics**, **Folder Sizes**, and **System** settings (QuickLook, startup synced with `StartupApproved\Run`, theme `Windows / Dark / Light`, studio accent presets, and built-in **GitHub Releases auto-updater**).

<p align="center">
  <img src="docs/screenshots/tray-folders.png" alt="ExplorerVision Optical Studio — tagged objects list" width="740" />
</p>

<p align="center">
  <img src="docs/screenshots/tray-system.png" alt="ExplorerVision Optical Studio — System and Auto-Update settings" width="740" />
</p>

---

## Hotkeys & Controls

| Action | Where | Behavior |
|---|---|---|
| **Space** | File Explorer / Desktop | Open / close QuickLook preview |
| **Esc** | QuickLook window | Close preview |
| **Ctrl + F** | QuickLook (code view) | Search lines in file |
| **Ctrl + Alt + Shift + G** | Global | Emergency Glass kill-switch (instantly disable DirectComposition glass) |
| **Right-click folder / file** | File Explorer | Open **Customize folder** or **Configure file tags** dialog |
| **Left-click tray icon** | Taskbar | Open ExplorerVision settings window |

---

## Project Architecture

```
ExplorerVision/
├── assets/
│   └── brand/                   # Brand logo, hero banner (SVG), and icons (PNG, ICO)
├── crates/
│   ├── explorer-glass-dwm/      # DWM probe, OS build detection & shared-visual ordinals
│   ├── explorer-glass-core/     # DirectComposition glass pipeline, Blue Noise & rounded rims
│   ├── explorer-glass-sandbox/  # Standalone glass testing & verification sandbox
│   ├── explorer-tags-core/      # Core: desktop.ini, NTFS ADS (:ExplorerTags),
│   │                            # NTFS File ID, Win32 FindFirstFileExW + bottom-up cache,
│   │                            # Named Pipe IPC broker & PDB symbol resolver
│   ├── explorer-tags-shell/     # COM In-Process DLL & Explorer hooks:
│   │                            # IExplorerCommand (folders & *), IPropertyStore,
│   │                            # MinHook for System.Size, sorting, FolderTypes & DUI70
│   ├── explorer-tags-ui/        # Native Slint GUI for folder/file tags, colors & icons
│   └── explorer-tags-tray/      # Tray agent: QuickLook (WebView2 + WIC + resvg),
│                                # window FX, DLL injector & ReadDirectoryChangesW watcher
├── docs/screenshots/            # Application screenshots
├── Icons/                       # Built-in folder icon pack
├── res/                         # PropertySchema.propdesc & AppxManifest.xml
└── CHANGELOG.md                 # Version changelog
```

---

## Build from Source

### Requirements
* **OS:** Windows 10 or Windows 11 (64-bit).
* **Rust:** 1.80+ (`x86_64-pc-windows-msvc`).
* **Visual Studio Build Tools / MSVC C++**.

### Commands

```powershell
git clone https://github.com/Jent12312/ExplorerVision.git
cd ExplorerVision

cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release --workspace
```

Compiled binaries are output to `target\release\`:
* `ExplorerTags.dll` (register via `regsvr32 /s ExplorerTags.dll`)
* `ExplorerTagsUI.exe`
* `explorer-tags-tray.exe`

---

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
