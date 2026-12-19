# Участие в разработке ExplorerVision

Спасибо за интерес к проекту! Ниже собраны основные требования и правила сборки для комфортной работы с кодовой базой.

## Требования к окружению

* **ОС:** Windows 10 или Windows 11 (x64).
* **Rust:** 1.80+ (`x86_64-pc-windows-msvc`).
* **Visual Studio Build Tools / MSVC C++** (для линковки Win32 API и COM DLL).

## Структура workspace

* `crates/explorer-glass-dwm` — зондирование возможностей DWM и ординалов Win10/Win11.
* `crates/explorer-glass-core` — пайплайн DirectComposition (размытие, Blue Noise, тонировка, скругление углов и рамки).
* `crates/explorer-glass-sandbox` — изолированная песочница тестирования стекла вне `explorer.exe`.
* `crates/explorer-tags-core` — ядро: `desktop.ini`, NTFS File ID, кэш и движок подсчёта размеров папок, IPC-брокер, резолвер PDB-символов, тема.
* `crates/explorer-tags-shell` — COM In-Process DLL (`ExplorerTags.dll`) и внутрипроцессные хуки Проводника (`MinHook`).
* `crates/explorer-tags-ui` — окно настройки цвета, иконок и тегов папки (`ExplorerTagsUI.exe`, Slint).
* `crates/explorer-tags-tray` — фоновый агент трея (`explorer-tags-tray.exe`), QuickLook, контроллер окон Проводника, наблюдатель `ReadDirectoryChangesW`.

## Полезные команды

```powershell
# Запуск всех тестов
cargo test --workspace

# Проверка линтером
cargo clippy --workspace --all-targets

# Релизная сборка с LTO
cargo build --release --workspace
```

## Правила для Pull Request

1. Для новой функциональности или исправления багов добавляйте покрывающие юнит-тесты в соответствующий крейт.
2. Для всех новых `unsafe`-блоков обязательно добавляйте комментарий `// SAFETY: ...` (в проекте включён `undocumented_unsafe_blocks = "deny"`).
3. Перед отправкой PR убедитесь, что `cargo test --workspace` и `cargo clippy --workspace --all-targets` проходят без ошибок.
