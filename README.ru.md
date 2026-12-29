<p align="center">
  <img src="assets/brand/readme-hero.svg" alt="ExplorerVision — Нативное расширение Проводника Windows 10 / 11 на Rust" width="880" />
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
  <a href="README.md">English</a>
  &nbsp;·&nbsp;
  <strong>Русский</strong>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/releases/download/v2.4.1/ExplorerVision_Setup_v2.4.1.exe">Скачать установщик (v2.4.1)</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">Журнал изменений</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Jent12312/ExplorerVision/discussions">Обсуждения</a>
  &nbsp;·&nbsp;
  <a href="https://boosty.to/jents">Поддержать (Boosty)</a>
  &nbsp;·&nbsp;
  <a href="#сборка-из-исходников">Сборка из исходников</a>
</p>

# ExplorerVision

**ExplorerVision** добавляет в Проводник Windows 10 и 11 x64 цветные папки, теги для файлов и папок, размеры каталогов в столбце «Размер» и предпросмотр по пробелу. Оформление Проводника и панели задач можно настроить отдельно.

![Стекло в Проводнике Windows](docs/screenshots/explorer-glass.png)

## Что нового в 2.4.1

- **Оптимизация памяти и производительности в простое:** единый процессный GPU-контекст `D3D11`/`D2D1`/`DComp` с `IDXGIDevice3::Trim`, общий 512×512 тайл шума, 9-slice кромка, ограниченные GDI-буферы, событийный shared memory FX, ограниченный пул из 4 IPC-воркеров и отказ от фонового поллинга.
- **Скругление углов для «Пуска» и «Поиска»:** аппаратное сглаженное скругление через `Windows.UI.Composition`, наследующее общий радиус из **Стекло и оптика**.
- **Колонка «Размер» сразу после «Имя»:** перенос `System.Size` на 2-ю позицию во всех 10 шаблонах папок Проводника (опция в установщике + переключатель и кнопка **«Применить к открытым папкам»** в настройках).
- **Исправление второго монитора:** индивидуальные обои для каждого монитора (`CachedFiles` / `TranscodedImageCache_*` и живые обои `WorkerW`) и точное 1:1 выравнивание иконок рабочего стола при смешанном DPI и отрицательных координатах. [Все изменения с v2.4.0](CHANGELOG.md)

> Эффекты «Пуска» и поиска проверены на Windows 10 22H2 (`StartMenuExperienceHost.exe`, `SearchApp.exe`, `SearchUI.exe`). Вариант `SearchHost.exe` пока не поддерживается.

## Установка и обновление

1. Скачайте [ExplorerVision_Setup_v2.4.1.exe](https://github.com/Jent12312/ExplorerVision/releases/download/v2.4.1/ExplorerVision_Setup_v2.4.1.exe). Для проверки файла на [странице выпуска](https://github.com/Jent12312/ExplorerVision/releases/tag/v2.4.1) есть `SHA256SUMS.txt`.
2. Завершите копирование файлов перед перезапуском Проводника. Запустите установщик поверх предыдущей версии. Настройки и теги сохранятся.
3. Оставьте сброс представлений папок выключенным, если хотите сохранить текущие столбцы и сортировку. Чтобы применить новый модуль к уже открывавшимся системным окнам, при необходимости выйдите из сеанса Windows и войдите снова.
4. Щёлкните по значку ExplorerVision в трее. Обновления доступны в разделе **Система**.

Программа устанавливается для текущего пользователя в `%LOCALAPPDATA%\Programs\ExplorerTags`. Данные находятся в `%APPDATA%\ExplorerTags`. Прежнее имя ExplorerTags сохранено для совместимости.

## Первые шаги

| Задача | Как это сделать |
|---|---|
| Найти файлы одного проекта | Назначьте теги через контекстное меню. Включите столбец «Теги» и сгруппируйте по нему список или откройте «Объекты» в настройках. |
| Выделить папку | В меню «Настроить папку» выберите значок, цвет или введите HEX. Теги папок хранятся в `desktop.ini`, теги файлов — в дополнительном потоке NTFS. |
| Найти крупные папки | Включите расчёт размеров и выберите профиль нагрузки. При запущенном Everything используются его данные, иначе программа обходит папки и кэширует результат. |
| Настроить панель задач | Выберите единый профиль или разные параметры для рабочего стола, обычных и развёрнутых окон, «Пуска» и поиска. |
| Быстро отключить стекло | Нажмите **Ctrl + Alt + Shift + G**. |

## Предпросмотр QuickLook

Выберите файл или папку в Проводнике либо на рабочем столе и нажмите **Пробел**. Повторный **Пробел** или **Esc** закрывает окно. Для расширенного просмотра нужен WebView2, а поддержка отдельных изображений зависит от кодеков Windows.

<details>
<summary>Форматы и управление</summary>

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

</details>

## Скриншоты

<details>
<summary>Цвета папок и теги</summary>

![Размеры и группировка](docs/screenshots/explorer-folder-sizes.png)

![Значки и теги](docs/screenshots/folder-customizer.png)

![Выбор цвета](docs/screenshots/folder-customizer-color.png)

</details>

<details>
<summary>Настройки</summary>

![Параметры стекла](docs/screenshots/tray-glass.png)

![Объекты с тегами](docs/screenshots/tray-folders.png)

![Настройки размеров папок](docs/screenshots/tray-explorer-fx.png)

![Системные настройки](docs/screenshots/tray-system.png)

</details>

<details>
<summary>QuickLook</summary>

![Код](docs/screenshots/quicklook-code.png)

![Таблицы](docs/screenshots/quicklook-table.png)

![Markdown](docs/screenshots/quicklook-markdown.png)

![3D-модели](docs/screenshots/quicklook-3d.png)

</details>

## Сборка из исходников

Для Windows x64 установите стабильный Rust с целью `x86_64-pc-windows-msvc`, Visual Studio Build Tools с компонентами C++ и Windows SDK.

```powershell
git clone https://github.com/Jent12312/ExplorerVision.git
cd ExplorerVision
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked
cargo build --release --workspace --locked
```

В `target\release\` появятся расширение оболочки `ExplorerTags.dll`, модуль «Пуска» и поиска `ExplorerGlassUwp.dll`, диалог тегов `ExplorerTagsUI.exe` и приложение трея `explorer-tags-tray.exe`. Для установки используйте готовый выпуск.

[Участие в разработке](CONTRIBUTING.md) · [Сообщить об уязвимости](SECURITY.md)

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
