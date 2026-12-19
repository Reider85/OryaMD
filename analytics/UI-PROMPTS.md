# UI-PROMPTS.md

> Промпты для генерации кода UI-фазы OryaMD.
> Основано на: [UI-ARCHITECT.md](UI-ARCHITECT.md), [ARCHITECT.md](ARCHITECT.md), [ROADMAP.md](ROADMAP.md), [BACKLOG.md](BACKLOG.md), ADR.
> Общие правила и контракт IR/`ConvertOptions` из [MVP-PROMPTS.md](MVP-PROMPTS.md) §2 действуют, если ниже не указано иное.

---

## 1. Границы и порядок

**UI-MVP стартует после ALPHA-пресетов** (E7-4, промпт 3.8 [ALPHA-PROMPTS.md](ALPHA-PROMPTS.md)) и закрывается внутри ALPHA-стадии, до выхода из неё (см. [ROADMAP.md](ROADMAP.md) §3, [ADR-0011](adr/ADR-0011-core-gui-split.md)). Причина: auto-режим UI опирается на `--preset report|spreadsheet|api|book`, которых нет в MVP. UI-эпики в бэклоге — E13–E16 ([BACKLOG.md](BACKLOG.md)).

**Важное уточнение к UI-ARCHITECT.md §5:** в рамках UI-MVP auto-режим выбирает пресет по **формату файла** (`detect_format`) и простым правилам; auto-tuning через `DocProfile` (сигналы разделителя/шрифтов/плотности) переносится в **UI-ALPHA** — после стабилизации `DocProfile` (ALPHA E5). Это не отменяет `DocProfile` в core, а ограничивает объём UI-MVP.

| Стадия UI | Состав | Зависит от |
|---|---|---|
| **UI-MVP** | Tauri-оболочка, Simple-экран: dropzone, очередь, auto-пресет по формату, правило результата, базовая сводка; установщики CLI + GUI | MVP + ALPHA presets (E7-4) → конец ALPHA |
| **UI-ALPHA** | прогресс per-file, EventBridge, отмена, бейджи предупреждений, auto-tuning по `DocProfile` | streaming-события core + `DocProfile` |
| **UI-BETA** | Advanced-панель, полный маппинг контролов ↔ CLI, «показать команду» | все флаги CLI стабильны |
| **UI-PROD** | отчёт `--explain` per-file, история конвертаций, локализация | confidence-merge + `--explain` |

**Явно вне UI-MVP:** Advanced-режим, `--explain` в UI, история, локализация, прогресс per-file, отмена, warning-бейджи, `--allow-external`, настройки, папки-фильтры. Не добавлять их «заодно».

---

## 2. Контракт UI

Расположение (исправить относительно старых черновиков): `crates/oryamd-ui/` с `src-tauri/` и `src/` (см. UI-ARCHITECT.md §7). UI не содержит бизнес-логики конвертации; всё делает `oryamd-core`/`oryamd-decoders`/`oryamd-detect`.

```rust
// oryamd-ui/src-tauri (модели UI, не дублировать типы core)
pub struct QueueItem {
    pub input: PathBuf,
    pub output: PathBuf,          // вычисляется правилом §4.4 UI-ARCHITECT
    pub status: ItemStatus,
    pub stats: Option<FileStats>, // UI-MVP: базовые поля; расширение — UI-ALPHA
}
pub enum ItemStatus {
    Waiting,
    Converting,                   // UI-MVP: без обязательного процента (прогресс — UI-ALPHA)
    Done,
    Failed(UiError),
    Skipped(String),
}
pub struct FileStats {
    pub elapsed_ms: u64,
    pub output_bytes: u64,
    pub warnings: u32,            // счётчик; раскрытие/бейджи — UI-ALPHA
}
pub enum UiError {
    Format(String),
    Io(String),
    Unsupported { ext: String },
}
```

```rust
// Tauri commands (UI-MVP): enqueue, convert; cancel/открытие отчёта — UI-ALPHA
// События UI-MVP: Done { job, stats }, Failed { job, err }; Progress/Warning — UI-ALPHA.
```

**Правило результата (UI-ARCHITECT.md §4.4):**
- один файл → `<имя_исходника>.md` рядом с исходником;
- несколько файлов → каждый `<имя>.md` рядом со своим исходником;
- папка при drag&drop разворачивается рекурсивно в файлы; для каждого файла результат — рядом с этим файлом (структура каталогов сохраняется естественно), **не** один `папка.md`;
- коллизия имён (два файла с одинаковым stem в одной папке после разворачивания — например, `a.txt` и `a.csv`) → `Skipped`/`Failed` с понятной причиной, а не молчаливая перезапись;
- нет прав на запись рядом → `Failed` с понятным сообщением; fallback-диалог выбора каталога — вне UI-MVP (UI-ALPHA/BETA).

**Auto-режим UI-MVP:** `auto_options(path: &Path) -> ConvertOptions` использует только `detect_format` по расширению/содержимому и выбранный пресет:
- `xls|xlsx|csv|tsv` → `Preset::Spreadsheet`;
- `json|xml` → `Preset::Api` (в ALPHA core эти форматы ещё не декодируются; UI-MVP показывает `Unsupported` для них до BETA);
- `docx|xlsx|pdf|doc|odt|rtf|epub|html` → `Preset::Report` (или `Book` по простому правилу формата, без `DocProfile`);
- `txt` → `Preset::Report`;
- `--threads` — `available_parallelism`; `--detect=auto`; `--preset` явно фиксируется в `ConvertOptions`.
Auto не перекрывает ручные настройки (`manual > auto`) — заложить это в `OptionsBuilder`, даже если Advanced-панели в UI-MVP ещё нет.

---

## 3. UI-MVP — промпты

### 3.1 UI-MVP-1 Tauri-каркас, `QueueModel`, правило результата

**Зависит от:** ALPHA core + presets (E7-4).
**Источники:** UI-ARCHITECT.md §2–4, §7; ARCHITECT.md §11.

**Задание:** создай `crates/oryamd-ui/` (Tauri 2) и Rust-слой `src-tauri/{main.rs,commands.rs,session.rs,queue.rs,options.rs}`.

**Требования:**
1. Tauri 2-оболочка с минимальным TS-фронтендом (без тяжёлых фреймворков); окно Simple-режима.
2. `QueueModel`: `Vec<QueueItem>`, порядок = порядок добавления; методы `enqueue_paths`, `get_item`, `set_status`, `stats`; дубликаты одного пути игнорируются с сообщением; неподдерживаемый формат попадает в очередь как `Skipped`/`Failed` и не ломает остальные файлы.
3. Разворачивание папок при drag&drop рекурсивно в файлы (детерминированный порядок: лексикографический по пути); для каждого файла output вычисляется правилом §2; при коллизии — `Skipped`/`Failed` с причиной.
4. `commands.rs`: `enqueue(paths) -> Vec<QueueItem>` и `convert() -> ConvertSummary` (запускает конвертацию очереди через API `oryamd-core`/`oryamd-decoders`/`oryamd-detect`; UI-MVP — без `cancel`); `convert` не блокирует UI-поток (async/`spawn_blocking` или Tauri command);
5. `ConvertSummary` содержит количество успешных/ошибок/пропущенных и суммарные `FileStats`; правило результата показывается пользователю строкой в UI.
6. `OptionsBuilder`: из `Preset`/формата/потоков собирает `ConvertOptions`; типы опций — из `oryamd-core`, не дублировать. Явные ручные настройки (если появятся в store) имеют приоритет над auto; в UI-MVP store может быть минимальным (последний режим/настройки не нужны).
7. Логи/ошибки: ошибки ядра маппятся в `UiError` (никаких сырых `thiserror`-строк на экране); пути вывода не собираются из пользовательских имён без нормализации (защита от path traversal: использовать `file_name()`/`with_extension("md")`).
8. Тесты:
   - очередь: добавление файлов/папок (с вложенными), порядок, дубликаты, коллизии stem, неподдерживаемый файл;
   - правило результата: `report.docx` → `report.md` рядом; `archive/data/` с `a.txt`, `sub/b.csv` → `archive/data/a.md`, `archive/data/sub/b.md` (не `archive/data/data.md`);
   - `ConvertSummary` агрегация; `UiError`-маппинг;
   - отсутствие паники на пустой очереди/отсутствующем файле.

**Приёмка:** тесты п. 8; `cargo test -p oryamd-ui` (или workspace) зелёный; UI-слой не содержит логики декодирования.

---

### 3.2 UI-MVP-2 Auto-пресеты

**Зависит от:** 3.1, ALPHA presets.
**Источники:** UI-ARCHITECT.md §5 (с уточнением §1 этого файла), §6.2; ALPHA-PROMPTS.md §3.8.

**Задание:** реализуй `src-tauri/auto.rs` с `auto_options`.

**Требования:**
1. `auto_options(path: &Path, detected: FileFormat) -> ConvertOptions`:
   - выбирает `Preset` по правилам §2 UI-PROMPTS.md (spreadsheet/api/report/book);
   - берёт `Preset::options()` из core/CLI-слоя (единый источник истины для пресетов; не дублировать таблицу флагов в UI);
   - `threads = available_parallelism`, `detect = Auto`, `format = Auto`, `output = File(next to source)`/каталог обработки.
2. Не использовать `DocProfile` в UI-MVP (auto-tuning по `DocProfile` — UI-ALPHA); не вызывать `DocProfile::scan` из UI-MVP.
3. Для форматов, не поддерживаемых ALPHA core (json/xml/pdf и т.п.), `auto_options` не падает: выбирает пресет, но при попытке конвертации UI покажет `Unsupported`/`Failed` (или очередь помечает как неподдерживаемый — согласовать с 3.1 и покрыть тестом).
4. Детерминизм: один и тот же путь/формат → одинаковый `ConvertOptions`; тест-таблица «путь/формат → preset/опции»; явные пользовательские настройки (если заданы) перекрывают auto.
5. Тесты:
   - `report.docx` → `Preset::Report`; `data.csv` → `Preset::Spreadsheet`; `dump.json` → `Preset::Api`; `book.html` → `Preset::Report`/`Book` по правилу; `notes.txt` → `Preset::Report`;
   - `threads` ≥ 1; `detect=Auto`;
   - повторный вызов даёт равенство; отсутствие `DocProfile`-вызовов (тест/структурная проверка).

**Приёмка:** тесты п. 5; таблица auto-решений документирована; ручные настройки имеют приоритет.

---

### 3.3 UI-MVP-3 SimpleView

**Зависит от:** 3.1, 3.2.
**Источники:** UI-ARCHITECT.md §4; §10 (доступность — базово).

**Задание:** реализуй минимальный Simple-экран в `src/` (`views/simple.ts`, `queue.ts`) и связку с Tauri commands.

**Требования:**
1. Элементы: dropzone (drag&drop файлов и папок + клик-выбор файлов/папок как равноценная альтернатива), список очереди (имя входа → имя выхода, статус, время/ошибка), кнопка «Конвертировать», постоянная строка «Результаты сохраняются рядом с исходными файлами», свёрнутая базовая сводка после партии.
2. В Simple нет: выбора формата вывода/профиля/пресета/чувствительности/потоков, Advanced-ссылки/панели (UI-BETA), прогресс-баров per-file (UI-ALPHA), кнопки отмены (UI-ALPHA), warning-бейджей с раскрытием (UI-ALPHA). Допустим текстовый статус `Converting`/`Done`/`Failed`/`Skipped`.
3. Доступность: dropzone — кнопка с aria-атрибутами; список очереди доступен с клавиатуры; drag&drop имеет click-альтернативу; контраст WCAG AA; тексты интерфейса — через таблицу ключей (RU/EN не обязательно в UI-MVP, но строки не хардкодить в логике; допустим словарь ключей).
4. Безопасность: UI не читает содержимое файлов сам; всё через core; пути вывода не принимают пользовательские строки; нет `--allow-external`.
5. Обработка ошибок: `UiError` → понятные сообщения (Format/Io/Unsupported), сводка не блокирует получение результата; предупреждения не считаются ошибкой (счётчик в `FileStats`).
6. Тесты: компонентные/юнит-тесты парсинга состояния очереди/сводки (без реального Tauri runtime, если возможно), smoke-тест сборки фронтенда; ручной сценарий описан в README/PR (drag&drop файла, папки, ошибка, повтор).

**Приёмка:** UI-MVP-экран работает по сценарию «перетащил файлы → нажал Конвертировать → получил .md рядом → увидел сводку»; в Simple нет лишних настроек.

---

## 4. UI-ALPHA — не входит в UI-MVP (заготовки)

### 4.1 UI-ALPHA-1 EventBridge и прогресс

**Зависит от:** UI-MVP + streaming-события core (нужен стабильный канал событий; если в core его нет — сначала добавить его в core/ALPHA-промпте, не в UI).
**Источники:** UI-ARCHITECT.md §4.3, §7.1, §9.4; ADR-0009 (только как ориентир, событийная модель — BETA).

Требования: `UiEvent::{Progress, Warning, Done, Failed}`; `Progress { job, pct: Option<f32>, stage: Detecting|Decoding|Heuristics|Rendering }`; Warning из tracing-лога/событий конвейера; EventBridge подписывается на bounded-каналы ядра и не тормозит конвейер; прогресс для mmap/ZIP/PDF по обработанным байтам/записям/страницам, для неизвестного размера — `None` (indeterminate); маппинг `CoreEvent → UiEvent` покрыт тестом; отмена по файлу/партии обрывает конвейер на границе чанка и удаляет частичный вывод; тесты на маппинг и отсутствие блокировки (bounded-канал, медленный UI).

### 4.2 UI-ALPHA-2 Auto-tuning по `DocProfile` и warning-бейджи

**Зависит от:** UI-ALPHA-1, ALPHA `DocProfile` (E5).
Требования: `auto_options` дополняется сигналами `DocProfile` по таблице UI-ARCHITECT.md §5.2 (CSV-разделитель, PDF-скан, JSON/XML-вложенность — по мере поддержки форматов); все auto-решения логируются для будущего Advanced; бейдж «N элементов преобразованы приблизительно» агрегирует `Unknown`/пониженный confidence и раскрывается в детали; manual > auto сохраняется. Тесты: сигнал → ожидаемое уточнение; ручная настройка не перетирается; бейдж считается из событий/статистики.

---

## 5. UI-BETA / UI-PROD (кратко, вне текущих промптов)

- **UI-BETA:** Advanced-панель по UI-ARCHITECT.md §6, полный `OptionsBuilder`/`SettingsStore`, кнопка «показать команду», таблица «контрол UI ↔ флаг CLI ↔ опция core» с тестом-таблицей.
- **UI-PROD:** отчёт `--explain` per-file, история конвертаций, локализация (RU/EN), открытие папки с результатами.

---

## 6. Критерии приёмки UI-MVP

- [ ] Tauri 2-каркас в `crates/oryamd-ui/`; Simple-режим без настроек и Advanced-панели.
- [ ] Dropzone принимает файлы и папки; папки разворачиваются рекурсивно в файлы; порядок детерминирован.
- [ ] Очередь: `Waiting`/`Converting`/`Done`/`Failed`/`Skipped`; дубликаты/коллизии/неподдерживаемые форматы не ломают партию.
- [ ] Auto-пресет по формату (`Spreadsheet`/`Api`/`Report`/`Book`), `DocProfile` в UI-MVP не используется; ручные настройки > auto.
- [ ] Правило результата: `.md` рядом с каждым исходником; для папок — рядом с каждым файлом (не `папка.md`).
- [ ] `ConvertOptions`/пресеты берутся из core/CLI-слоя, без дублирования таблицы флагов.
- [ ] Сводка после партии: успешно/ошибки/пропуски + базовая статистика; `UiError`-маппинг понятен пользователю.
- [ ] UI не читает содержимое файлов напрямую; path traversal исключён; `--allow-external` недоступен.
- [ ] Тесты: очередь/правило результата/auto/ошибки; `cargo test` и сборка фронтенда зелёные.
