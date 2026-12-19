<p align="center">
  <img src="assets/brand/readme-hero.svg" alt="ExplorerVision — Нативное расширение Проводника Windows 10 / 11 на Rust" width="880" />
</p>

<p align="center">
  <a href="https://github.com/Jent12312/ExplorerVision/releases/latest"><img src="https://img.shields.io/github/v/release/Jent12312/ExplorerVision?style=flat-square&color=7C3AED&label=Version" alt="Version 2.3.1" /></a>
  <a href="https://github.com/Jent12312/ExplorerVision/actions/workflows/ci.yml"><img src="https://github.com/Jent12312/ExplorerVision/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/Jent12312/ExplorerVision/releases"><img src="https://img.shields.io/github/downloads/Jent12312/ExplorerVision/total?style=flat-square&color=7C3AED&label=Downloads" alt="Downloads" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-2021-DEA584?style=flat-square&logo=rust" alt="Rust 2021" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/UI-Slint%20Fluent-8B5CF6?style=flat-square" alt="Slint UI" /></a>
  <a href="https://microsoft.com/windows"><img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-6D28D9?style=flat-square" alt="Windows 10/11 x64" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPLv3%20%2F%20Commercial-10B981?style=flat-square" alt="Dual License: GPLv3 / Commercial" /></a>
  <img src="https://img.shields.io/badge/Runtime-Zero%20Dependencies-5B21B6?style=flat-square" alt="Zero External Runtime" />
</p>

<p align="center">
  <a href="README.md">English</a>
  &nbsp;·&nbsp;
  <strong>Русский</strong>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/releases/latest">Скачать установщик (v2.3.1)</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">Журнал изменений</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/discussions">Обсуждения</a>
  &nbsp;·&nbsp;
  <a href="https://boosty.to/jents">Поддержать (Boosty)</a>
  &nbsp;·&nbsp;
  <a href="#сборка-из-исходников">Сборка из исходников</a>
</p>

**ExplorerVision** *(ранее **ExplorerTags**)* — нативное расширение для Проводника Windows 10 и 11 на **Rust + Slint + MinHook**, которое объединяет **текстурное стекло DirectComposition** (для Проводника и панели задач), **цветные папки**, **нативные мульти-теги для папок и любых файлов**, **размеры папок** прямо в родной колонке **«Размер»**, **кастомизацию интерфейса Проводника** и мгновенный предпросмотр по клавише **Пробел** (QuickLook) с WebView2, 3D-просмотром, студийным медиаплеером и пагинацией.

> [!NOTE]
> **О переименовании:** Начиная с версии **v2.1.0**, проект **ExplorerTags** переименован в **ExplorerVision** (`Jent12312/ExplorerVision`). Для бесшовного обновления с v2.0.0 без потери пользовательских данных и настроек внутренние имена крейтов, бинарников (`ExplorerTags.dll`, `ExplorerTagsUI.exe`, `explorer-tags-tray.exe`), ключи реестра и каталог `%APPDATA%\ExplorerTags` сохранены прежними.

---

## Краткий обзор

| Модуль | Что добавляет в Проводник Windows |
|---|---|
| **Стекло Проводника и панели задач** | Аппаратное текстурное стекло **DirectComposition** на Windows 10 и 11 (блюр `0–60 px`, зерно Blue Noise, скруглённые углы, кастомный оверлей кнопок заголовка, стекло панели задач) |
| **Теги и цвета файлов/папок** | Мульти-теги для любых файлов (NTFS ADS) и папок (`desktop.ini`), нативные колонки **«Теги»** (`System.Keywords`) и **«Тег проекта»**, группировка, сортировка и студия 8-слойных `.ico` |
| **Нативные размеры папок** | Реальные размеры папок прямо в колонке **«Размер»** (`байт / КБ / МБ / ГБ / ТБ`), IPC к Everything (`< 1 мс`) или быстрый Win32-обход с bottom-up кэшем |
| **Explorer FX** | Зебра-строки в списке (`dui70.dll`), скрытие рамки фокуса и нативная интеграция в интерфейс Проводника |
| **QuickLook по Пробелу** | Мгновенный предпросмотр на базе WebView2: подсветка кода, Markdown, сортируемые таблицы CSV/TSV/XLSX, чистый PDF, офлайн 3D (`.obj`/`.stl`/`.glb`), медиаплеер и RAW/HEIC/SVG |

<p align="center">
  <img src="docs/screenshots/explorer-glass.png" alt="ExplorerVision — текстурное стекло DirectComposition в Проводнике Windows" width="840" />
</p>

<p align="center">
  <img src="docs/screenshots/explorer-folder-sizes.png" alt="Проводник Windows с цветными папками, группировкой по тегам, размерами папок и прозрачностью" width="840" />
</p>

---

## Установка и обновление

1. Скачайте **`ExplorerVision_Setup_v2.3.1.exe`** со страницы [GitHub Releases](https://github.com/Jent12312/ExplorerVision/releases/latest).
2. Запустите установщик — **права администратора не требуются** (установка в `%LOCALAPPDATA%\Programs\ExplorerTags`, данные в `%APPDATA%\ExplorerTags`).
3. Оставьте включённой опцию **«Показать столбец «Теги» в уже открытых папках»**, чтобы колонка **«Теги»** сразу появилась во всех папках.
4. Обновление с **ExplorerTags v2.0.0** проходит автоматически и сохраняет все ваши теги, пользовательские иконки и настройки.

---

## Ключевые возможности

### 1. Нативные теги для файлов и папок + Студия цвета папок
* **Любые типы файлов (NTFS Alternate Data Streams):** ПКМ по любому файлу позволяет назначить теги, которые безопасно хранятся в `<файл>:ExplorerTags` с резервной синхронизацией в `%APPDATA%\ExplorerTags\registry.json` — **без изменения байтов и контрольной суммы файла**.
* **Папки (`desktop.ini` + Студия цвета):** В контекстном меню Проводника доступен пункт **«Настроить папку...»** — цвет, иконка и мульти-теги.
* **Нативная интеграция с Проводником:** Отображение в колонках **«Тег проекта»** (`ExplorerTags.ProjectTag`) и **«Теги»** (`System.Keywords`) с группировкой, сортировкой, панелью подробностей (`PreviewDetails` / `FullDetails`) и всплывающими подсказками (`InfoTip`). Объединение с родными метаданными (`.jpg`, `.docx`, `.mp4` и др.) без дубликатов.
* **Столбец «Теги» по умолчанию:** При установке/регистрации `ExplorerTags.dll` стандартные шаблоны папок (`Generic`, `Documents`, `Downloads`, `Pictures`, `Music`, `Videos`, `StorageProvider*`, `LibraryFolder`) получают столбец `System.Keywords` сразу после «Размер» (аккуратно удаляется при деинсталляции).
* **Мульти-теги и цвета по умолчанию:** Можно назначать сразу несколько тегов на объект; при выборе тега у папки автоматически подставляется закреплённый за ним цвет.
* **Студия цвета папок (2D HSV / HEX и иконки Violet):** Генерация 8-слойных `.ico` (16×16 – 256×256) прямо в памяти с помощью встроенного 2D HSV / HEX пикера, 6 фирменных иконок семейства Violet (`Violet`, `Indigo`, `Lavender`, `Magenta`, `Cyan`, `Emerald`) и каталог классических папок.
* **Защита от переименования (NTFS File ID):** Отслеживание 128-битного `FILE_ID_128` сохраняет привязку тегов при переименования и перемещении папок.

<p align="center">
  <table>
    <tr>
      <td align="center" width="50%">
        <img src="docs/screenshots/folder-customizer.png" alt="Окно настройки папки ExplorerVision — фирменные иконки Violet и теги" width="420" /><br />
        <sub><strong>Фирменные иконки и теги</strong> — набор Violet и быстрый выбор тегов</sub>
      </td>
      <td align="center" width="50%">
        <img src="docs/screenshots/folder-customizer-color.png" alt="Окно настройки папки ExplorerVision — встроенный 2D HSV-пикер цвета" width="420" /><br />
        <sub><strong>Встроенный 2D HSV / HEX пикер</strong> — точная настройка цвета папки и символа</sub>
      </td>
    </tr>
  </table>
</p>

### 2. Размер папок в родной колонке «Размер» (`System.Size`)
* **Нативное отображение и единицы (`байт / КБ / МБ / ГБ / ТБ`):** Внутрипроцессные перехваты `windows.storage.dll` и `propsys.dll` (`PSFormatForDisplay` / `PSFormatForDisplayAlloc`) выводят размер папок в штатной колонке **«Размер»** и автоматически масштабируют единицы для файлов и папок вместо принудительных КБ.
* **Правильная сортировка:** Папки корректно сортируются по своему размеру как внутри группы папок, так и в смешанном режиме вместе с файлами.
* **Быстрый движок, bottom-up кэш и нулевой фоновый шторм:**
  * При запущенном **Voidtools Everything** размеры запрашиваются мгновенно через IPC (`< 1 мс`).
  * Без Everything используется нативный Win32-обход на базе `FindFirstFileExW` (`FIND_FIRST_EX_LARGE_FETCH`) с **bottom-up кэшированием подпапок** (до глубины 3) и двухконтурным планировщиком **Fast Lane / Deep Lane (LIFO)**.
  * Посчитанные размеры сохраняются на диск (`%APPDATA%\ExplorerTags\folder_sizes.json`) и мгновенно подгружаются после перезагрузки ПК.
  * Фоновый наблюдатель `ReadDirectoryChangesW` (без прав администратора) помечает изменённые узлы в памяти без лишней нагрузки на диск и пересчитывает только открытые пользователем папки.
* **Контроль нагрузки на диск и фильтры:**
  * **Тихий (по умолчанию, до ~10% диска):** фоновый поток `THREAD_MODE_BACKGROUND_BEGIN` с адаптивными паузами между батчами.
  * **Средний (~35% диска)** и **Быстрый** — переключаются мгновенно прямо во время обхода.
  * Тумблеры: смешанная сортировка папок с файлами, сетевые диски и **«Считать системные папки (Windows, Program Files, ProgramData)»** с предупреждением.

### 3. Стекло Проводника (DirectComposition) и кастомизация UI (`ExplorerTags.dll`)
Встроенный резолвер PDB-символов (`pe_symbols.rs` с кэшированием RVA в `%APPDATA%\ExplorerTags\symbol_offsets.json`), `minhook` и собственный композитор **DirectComposition** преображают Проводник и панель задач нативно:
* **Текстурное стекло для Проводника и панели задач:** размытие по Гауссу (`0–60 px`), насыщенность (`0–200%`), процедурное зерно Blue Noise (`Мелкий песок`, `Крупный мат`, `Морозное`), раздельный HEX-цвет и плотность тонировки для тёмной и светлой тем, блик кромки `1 px`, DPI-скругление углов (`0–24 px`), кастомный оверлей кнопок (`_ / □ / ❐ / ×`), синхронизация DPI нескольких мониторов и ресайз по всем краям/углам.
* **Стекло панели задач (`Shell_TrayWnd` и `Shell_SecondaryTrayWnd`):** единый профиль по умолчанию или 4 раздельных состояния (`Рабочий стол`, `Обычные окна`, `Развёрнутое`, `Пуск / Поиск`) с GPU-анимацией и защитой `SetWindowCompositionAttribute` на основном и дополнительных мониторах.
* **Мгновенные `< 16 мс` настройки и безопасность:** все параметры применяются в реальном времени без перезапуска Проводника, есть пресеты и аварийное отключение по **`Ctrl + Alt + Shift + G`**.
* **Зебра-строки и чистый список:** мягкая подсветка строк (`dui70.dll`) и скрытие пунктирной рамки фокуса.

<p align="center">
  <img src="docs/screenshots/tray-glass.png" alt="Вкладка «Стекло и оптика» в параметрах ExplorerVision" width="740" />
</p>

<p align="center">
  <img src="docs/screenshots/tray-explorer-fx.png" alt="Вкладка «Размеры папок» в параметрах ExplorerVision" width="740" />
</p>

### 4. Быстрый предпросмотр по клавише «Пробел» (QuickLook)
Нажмите **Пробел** на любом файле или папке в Проводнике или на Рабочем столе (с защитой от облачных placeholder-ов OneDrive/iCloud). В шапке отображается контурный бейдж тегов и переключатель страниц.

| Категория | Поддерживаемые форматы и возможности |
|---|---|
| **Код и текст** | Выделяемая подсветка синтаксиса через WebView2, поиск по строкам (`Ctrl+F`), UTF-16 LE/BE, UTF-8, CP_ACP, **пагинация по 500 строк** |
| **Markdown** | GitHub-стилизация Markdown со строгим CSP и локальной картой ассетов |
| **Таблицы** | **CSV / TSV / XLSX** с автоопределением разделителя, сортировкой и копированием в WebView2, **пагинация по 200 строк** |
| **PDF** | Нативный Chromium PDF в WebView2 без верхней панели инструментов (`#toolbar=0&navpanes=0&view=FitH`) |
| **3D-модели** | Офлайн **WebGL2 3D-вьюер** для `.obj`, `.stl` и `.glb` |
| **Аудио и видео** | Кастомный студийный медиаплеер: автозапуск, перемотка `−5с / +5с`, скраббер, сохраняемая громкость, скорость `0.5x–2x`, повтор и полноэкранный режим |
| **Изображения и RAW** | Обычные изображения (`100% / По окну`), **SVG** через `resvg`, **HEIC, HEIF, AVIF, TIFF, JXR, DDS** и **RAW** (`.dng`, `.cr2`, `.nef`, `.arw`, `.orf`, `.rw2`) через Windows WIC |
| **Офис и архивы** | `.docx` / `.doc`, `.pptx` / `.ppt` (мгновенный текстовый вид), `.odt` / `.ods`, `.zip` (декодирование кириллицы CP866/OEM) и папки (расчёт размера) |

* **Без лишней нагрузки в простое:** Ленивая STA-инициализация WebView2 автоматически выгружает `msedgewebview2.exe` через 180 сек простоя; при отсутствии WebView2 Runtime выполняется откат на Slint-рендер. Внутри — асинхронный STA-воркер и LRU-кэш превью.

<p align="center">
  <table>
    <tr>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-code.png" alt="QuickLook WebView2 — подсветка синтаксиса кода и бейдж тегов" width="420" /><br />
        <sub><strong>Просмотр кода</strong> — выделяемая подсветка синтаксиса и бейдж тегов</sub>
      </td>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-3d.png" alt="QuickLook — офлайн WebGL2 3D-вьюер для OBJ, STL и GLB" width="420" /><br />
        <sub><strong>Офлайн WebGL2 3D-вьюер</strong> — <code>.obj</code>, <code>.stl</code>, <code>.glb</code></sub>
      </td>
    </tr>
    <tr>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-table.png" alt="QuickLook — сортируемые и копируемые таблицы CSV/TSV/XLSX" width="420" /><br />
        <sub><strong>Сортируемые таблицы</strong> — CSV / TSV / XLSX с копированием по клику</sub>
      </td>
      <td align="center" width="50%">
        <img src="docs/screenshots/quicklook-markdown.png" alt="QuickLook — GitHub-стилизация Markdown" width="420" /><br />
        <sub><strong>Markdown в стиле GitHub</strong> — переключение Превью / Код</sub>
      </td>
    </tr>
  </table>
</p>

### 5. Ассистент в системном трее (`explorer-tags-tray`)
* **Интерфейс Optical Studio** со сворачиваемой боковой панелью: вкладка **«Объекты»** со списком всех размеченных папок и файлов, фильтром `Все / Папки / Файлы`, поиском, отображением размера и автоматической синхронизацией тегов с диском.
* Управление справочником **«Теги»**, настройками **«Стекло и оптика»**, **«Размеры папок»** и разделом **«Система»** (QuickLook, автозапуск с синхронизацией `StartupApproved\Run`, тема `Как в Windows / Тёмная / Светлая`, акцент студии и встроенное **автообновление через GitHub Releases**).

<p align="center">
  <img src="docs/screenshots/tray-folders.png" alt="Ассистент в системном трее Optical Studio — список размеченных объектов" width="740" />
</p>

<p align="center">
  <img src="docs/screenshots/tray-system.png" alt="Ассистент в системном трее Optical Studio — раздел «Система» и автообновление" width="740" />
</p>

---

## Горячие клавиши и управление

| Действие | Где работает | Что происходит |
|---|---|---|
| **Space (Пробел)** | Проводник / Рабочий стол | Открыть / закрыть быстрый предпросмотр (QuickLook) |
| **Esc** | Окно QuickLook | Закрыть предпросмотр |
| **Ctrl + F** | QuickLook (режим кода) | Поиск по строкам файла |
| **Ctrl + Alt + Shift + G** | В любом месте | Аварийное отключение стекла DirectComposition |
| **ПКМ по папке / файлу** | Проводник Windows | Открыть **«Настроить папку...»** или **«Настроить теги файла...»** |
| **ЛКМ по иконке трея** | Панель задач | Открыть окно параметров ExplorerVision |

---

## Архитектура проекта

```
ExplorerVision/
├── assets/
│   └── brand/                   # Фирменный логотип, баннер (SVG) и иконки (PNG, ICO)
├── crates/
│   ├── explorer-glass-dwm/      # Зондирование DWM, версии ОС и ординалы Shared Visual
│   ├── explorer-glass-core/     # Пайплайн DirectComposition, Blue Noise и скруглённые рамки
│   ├── explorer-glass-sandbox/  # Изолированная песочница тестирования стекла
│   ├── explorer-tags-core/      # Ядро: desktop.ini, NTFS ADS (:ExplorerTags),
│   │                            # NTFS File ID, Win32 FindFirstFileExW + bottom-up кэш,
│   │                            # IPC-брокер Named Pipe и резолвер PDB-символов
│   ├── explorer-tags-shell/     # COM In-Process DLL и внутрипроцессные хуки Explorer:
│   │                            # IExplorerCommand (папки и *), IPropertyStore,
│   │                            # MinHook для System.Size, сортировки, FolderTypes и DUI70
│   ├── explorer-tags-ui/        # Нативный Slint GUI настройки тегов, цветов и иконок
│   └── explorer-tags-tray/      # Фоновый агент трея: QuickLook (WebView2 + WIC + resvg),
│                                # контроллер окон, инжектор и наблюдатель ReadDirectoryChangesW
├── docs/screenshots/            # Скриншоты приложения
├── Icons/                       # Набор готовых иконок папок
├── res/                         # Схема свойств (PropertySchema.propdesc) и AppxManifest.xml
└── CHANGELOG.md                 # Журнал изменений по версиям
```

---

## Сборка из исходников

### Требования
* **ОС:** Windows 10 или Windows 11 (64-bit).
* **Rust:** 1.80+ (`x86_64-pc-windows-msvc`).
* **Visual Studio Build Tools / MSVC C++**.

### Команды сборки

```powershell
git clone https://github.com/Jent12312/ExplorerVision.git
cd ExplorerVision

cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release --workspace
```

Готовые бинарники появятся в `target\release\`:
* `ExplorerTags.dll` (регистрируется через `regsvr32 /s ExplorerTags.dll`)
* `ExplorerTagsUI.exe`
* `explorer-tags-tray.exe`

---

## Поддержать разработку

Если ExplorerVision экономит вам время, вы можете поддержать развитие проекта:

* **Boosty (карты РФ и зарубежные карты):** https://boosty.to/jents
* **USDT (TRC-20):** `TPGK1k7qynFsgck4t8J3LYANtAiEeJMYoE`
* **TON / USDT (TON):** `UQDaFAFwj2_4iEk9Vu7TL1cHSr4YaapMf3CKhm6Yn0OkM7It`

---

## Лицензия

Проект распространяется по модели **двойного лицензирования (Dual-License)**:
* **Открытая лицензия:** [GNU GPLv3](LICENSE) — бесплатно для личного использования и open-source проектов на условиях GPLv3.
* **Коммерческая лицензия:** [LICENSE-COMMERCIAL.md](LICENSE-COMMERCIAL.md) — для использования или встраивания в закрытые коммерческие продукты. Контакты: `atabek12312@gmail.com` / Telegram [@Atabek12312](https://t.me/Atabek12312).
