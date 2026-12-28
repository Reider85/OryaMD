# MVP-PROMPTS.md

> Промпты для генерации кода MVP-фазы OryaMD.
> Основано на: [ARCHITECT.md](ARCHITECT.md), [ROADMAP.md](ROADMAP.md), [BACKLOG.md](BACKLOG.md), ADR.
>
> **Границы фазы:** только эпики **E1–E4** (ядро, txt/csv/html, эвристики v0, CLI + петля качества).
> ALPHA-промпты вынесены в [ALPHA-PROMPTS.md](ALPHA-PROMPTS.md), UI — в [UI-PROMPTS.md](UI-PROMPTS.md).
> UI-MVP требует ALPHA-пресетов и `DocProfile`, поэтому в MVP-фазу не входит.

---

## 1. Цели и DoD MVP

**Цель MVP:** работающий сквозной конвейер `source → format detect → decoder → IR → detect → GFM renderer → writer` на форматах txt, csv, html с измеримыми метриками качества.

**DoD MVP:**

| Метрика | Значение |
|---|---|
| Память на 1 ГиБ txt/csv | ≤ 64 МиБ сверх буферов (пиковая heap-аллокация в синтетическом тесте) |
| Потерянные непробельные символы | 0 (property-тест по правилам §2.5) |
| Полнота таблиц на txt/csv-корпусе | ≥ 70 % (метрика §6.3) |
| Детерминизм вывода | повторный прогон и `--threads 1` vs `--threads N` совпадают побайтово |

**Эпики MVP:** E1 (ядро конвейера), E2 (декодеры txt/csv/html), E3 (эвристики v0), E4 (CLI, golden-корпус, property-тесты, CI).

**Осознанно вне MVP:** `DocProfile`, confidence-merge, `--preset`, `--explain`, docx/xlsx/pdf/json/xml, batch-режим (`--recursive`, `--parallel`, `--out-dir`), event-logging BETA, `HttpStream`, UI, FFI/упаковка.

---

## 2. Общий контракт (обязателен для всех промптов)

### 2.1 Правила работы агента

1. Работай в Rust workspace из §2.2. Код на Rust, идентификаторы на английском, сообщения CLI/ошибок — на русском или английском, но единообразно.
2. Следуй публичному контракту §2.3. Не вводи альтернативные типы и функции с теми же обязанностями. Если контракт противоречит задаче — остановись и явно опиши противоречие в ответе, не выбирай молча.
3. Не оставляй `TODO`, `unimplemented!()`, `todo!()`, `panic!()` в путях обработки входных данных. Заглушки допустимы только для crate `oryamd-tabular` в MVP.
4. Запрещён `unsafe` (в `oryamd-core`, `oryamd-detect`, `oryamd-decoders`, `oryamd-cli` — `#![forbid(unsafe_code)]`). Единственное исключение — один изолированный вызов `memmap2::Mmap::map` в `oryamd-core::source` с `#[allow(unsafe_code)]` и safety-комментарием; при сомнении используй `BufReader`.

> Уточнение (BF-12): разрешено второе, строго изолированное исключение —
> тестовый counting `GlobalAlloc` в `crates/oryamd-cli/tests/large_file.rs`
> (ignored-тест 6.5), с локальным `#[allow(unsafe_code)]` и `// SAFETY:`-комментариями
> на каждой операции. Исключение действует только на этот integration-тест:
> `oryamd-core` остаётся на `#![deny(unsafe_code)]`, остальные крейты — на
> `#![forbid(unsafe_code)]`, в библиотечных путях `unsafe` не появляется.
5. Не используй `HashMap`/`HashSet` для данных, влияющих на вывод, порядок блоков, колонок или обход аннотаций. Порядок задаётся `Vec`, `BTreeMap` или `IndexMap`.
6. Любой публичный API документируй (`///`). Крейты должны собираться с `#![warn(missing_docs)]`; CI проверяет `cargo doc --no-deps` с `RUSTDOCFLAGS="-D warnings"`.
7. Перед сдачей выполняй: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
8. Детерминизм: никаких меток времени, случайных чисел, путей ОС и абсолютных путей в Markdown-выводе. Переводы строк в выводе — только `\n` (LF), включая Windows. Один и тот же вход даёт байт-в-байт один и тот же выход при любом `--threads`.
9. Память: не накапливай документ целиком. Буферы чтения — 1–8 МиБ (по умолчанию 4 МиБ), каналы bounded, размер `TableChunk` — не более `TABLE_CHUNK_MAX_ROWS` строк и `TABLE_CHUNK_MAX_BYTES` байт текста, размер абзацного буфера — не более `PARAGRAPH_MAX_BYTES`.
10. Каждый промпт должен давать компилируемый код и тесты, которые реально запускаются, а не псевдокод. Тесты не должны зависеть от машины/ОС/скорости интернета; тяжёлые тесты помечай `#[ignore]`.

### 2.2 Workspace и зависимости

Структура MVP-workspace (создаётся промптом 3.1):

```text
oryamd/
├── Cargo.toml                 # [workspace]
├── rust-toolchain.toml        # stable + rustfmt + clippy
└── crates/
    ├── oryamd-core/           # IR, рендерер, reader/ByteSource, pipeline-примитивы, ошибки, ConvertOptions
    ├── oryamd-decoders/       # Decoder trait, реестр, txt/csv/html, общий encoding-хелпер
    ├── oryamd-tabular/        # MVP: заглушка; JSON/XML-маппер — BETA
    ├── oryamd-detect/         # эвристики v0 поверх IR, analyze()
    └── oryamd-cli/            # clap CLI convert/formats, tracing-subscriber
```

Зависимости (актуальные стабильные версии, зафиксированные в `Cargo.lock`):

| Crate | Зависимости |
|---|---|
| `oryamd-core` | `thiserror`, `memchr`, `memmap2` (только чтение файла), `tracing` (без инициализации subscriber) |
| `oryamd-decoders` | `oryamd-core`, `encoding_rs`, `chardetng`, `csv`, `html5ever` (tokenizer) или `lol_html`, `memchr`, `tracing` |
| `oryamd-detect` | `oryamd-core`, `memchr`, `tracing` |
| `oryamd-tabular` | `oryamd-core` |
| `oryamd-cli` | `oryamd-core`, `oryamd-decoders`, `oryamd-detect`, `clap` (derive), `tracing`, `tracing-subscriber`, `thiserror` |
| dev-зависимости workspace | `proptest`, `tempfile`, `criterion`, `assert_cmd`, `predicates` |

Запрещённые в MVP зависимости: `tokio`/async-runtime, `serde_json` в ядре (аннотации типизированы), `lol_html` и `html5ever` одновременно, `num_cpus` (используй `std::thread::available_parallelism()`).

### 2.3 Публичный контракт IR и конвейера

Уточнение к ARCHITECT.md §4: общие поля `source` и `annotations` вынесены в `Block`, чтобы не дублировать их в каждом варианте enum. Имена `Block`/`Span` сохраняются; тип содержимого блока называется `BlockKind`.

```rust
// oryamd-core::ir
pub enum SourceKind { Native, Detected, Raw }

pub enum Align { None, Left, Center, Right }

pub enum Span {
    Text(String),
    Bold(Vec<Span>),
    Italic(Vec<Span>),
    Code(String),
    Link { href: String, spans: Vec<Span> },
}

pub enum AnnotationValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<AnnotationValue>),
}

pub type Annotations = std::collections::BTreeMap<String, AnnotationValue>;

pub struct ListItem {
    pub depth: u8,
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

pub struct Block {
    pub kind: BlockKind,
    pub source: SourceKind,
    pub annotations: Annotations,
}

pub enum BlockKind {
    Heading { level: u8, spans: Vec<Span> },
    Paragraph { spans: Vec<Span> },
    Table { header: Vec<Span>, rows: Vec<Vec<Span>>, align: Vec<Align> },
    List { ordered: bool, start: u32, items: Vec<ListItem> },
    CodeBlock { lang: Option<String>, text: String },
    Quote { blocks: Vec<Block> },
    Rule,
    Image { src: String, alt: String },
    Unknown { raw: String, hint: Option<String> },
}

// Потоковая таблица: заменяет удержание BlockKind::Table целиком для больших таблиц.
pub struct TableChunk {
    pub table_id: u64,
    pub source: SourceKind,
    pub header: Vec<Span>,
    pub rows: Vec<Vec<Span>>,
    pub align: Vec<Align>,
    pub is_first: bool,
    pub is_last: bool,
    pub annotations: Annotations,
}

pub enum IrEvent {
    Block(Block),
    TableChunk(TableChunk),
}

pub type IrStream = Box<dyn Iterator<Item = Result<IrEvent, DecodeError>> + Send>;

// Стандартные ключи аннотаций MVP (расширение допустимо, но эти ключи обязательны):
// "original_marker" — исходный маркер списка/чекбокса, если он нормализован;
// "source_syntax"    — исходная пунктуация/разметка (===, ---, |---| и т.п.), заменённая Markdown;
// "confidence"       — Float в [0.0, 1.0] для Detected-блоков;
// "rule"             — Str, имя правила детектора;
// "has_header"       — Bool для таблиц, если шапка не распознана;
// "merged_cells"     — List записей {row, col, rowspan, colspan} при наличии.
```

```rust
// oryamd-core::source
// Уточнение (BF-08): mmap хранится в Cursor для отслеживания позиции, а
// потоковый Reader требует peek-контракта, чтобы read_head не терял байты
// для последующего Read (префикс хранится во внутреннем PrefixedReader).
pub trait PeekRead: std::io::Read + Send {
    fn read_head(&mut self, max_bytes: usize) -> Result<Vec<u8>, std::io::Error>;
}
pub enum ByteSource {
    Mmap(std::io::Cursor<memmap2::Mmap>),
    Reader(Box<dyn PeekRead>), // внутри BufReader с буфером 1–8 МиБ и replay-префиксом
    Cursor(std::io::Cursor<Vec<u8>>),
}
impl ByteSource {
    pub fn from_path(path: &std::path::Path, buffer_bytes: usize) -> Result<Self, IoError>;
    pub fn from_reader(reader: Box<dyn std::io::Read + Send>, buffer_bytes: usize) -> Self;
    pub fn from_cursor(bytes: Vec<u8>) -> Self;
    // Не «съевает» данные: последующий Read обязан вернуть эти же байты в начале.
    // Повторные вызовы идемпотентны.
    pub fn read_head(&mut self, max_bytes: usize) -> Result<Vec<u8>, IoError>;
}
// ByteSource реализует std::io::Read.
```

```rust
// oryamd-core::options
pub enum Format { Auto, Txt, Csv, Html }
pub enum FileFormat { Txt, Csv, Html }
pub enum EncodingChoice { Auto, Utf8, Utf16Le, Utf16Be, Windows1251 }
pub enum DetectMode { Auto, Force, Off }

pub struct ConvertOptions {
    pub format: Format,
    pub threads: usize,              // >= 1; 0 — ошибка конфигурации
    pub detect: DetectMode,
    pub html_selector: Option<String>,
    pub output: OutputTarget,
}
pub enum OutputTarget {
    Stdout,
    File(std::path::PathBuf),
    Directory(std::path::PathBuf),
}

pub struct DecodeCfg {
    pub encoding: EncodingChoice,
    pub html_selector: Option<String>,
    pub table_chunk_rows: usize,     // по умолчанию TABLE_CHUNK_MAX_ROWS
    pub table_chunk_bytes: usize,    // по умолчанию TABLE_CHUNK_MAX_BYTES
}
pub struct DetectCfg { pub mode: DetectMode }
```

```rust
// oryamd-core / oryamd-decoders / oryamd-detect / oryamd-core::render
pub const BUFFER_DEFAULT_BYTES: usize = 4 * 1024 * 1024;
pub const HEAD_SNIFF_BYTES: usize = 512;
pub const MAX_COLUMNS: usize = 512;
pub const TABLE_CHUNK_MAX_ROWS: usize = 4096;
pub const TABLE_CHUNK_MAX_BYTES: usize = 1024 * 1024;
pub const PARAGRAPH_MAX_BYTES: usize = 1024 * 1024;

// oryamd-decoders
pub trait Decoder: Send + Sync {
    fn id(&self) -> &'static str;
    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool;
    fn decode(&self, src: ByteSource, cfg: &DecodeCfg) -> Result<IrStream, DecodeError>;
}
pub fn detect_format(
    registry: &[Box<dyn Decoder>],
    path: Option<&std::path::Path>,
    head: &[u8],
) -> Result<FileFormat, DecodeError>;

// oryamd-detect (потоковый, с ограниченным окном lookahead)
pub fn analyze(input: IrStream, cfg: &DetectCfg) -> IrStream;

// oryamd-core::render
pub struct RenderStats {
    pub blocks: u64,
    pub tables: u64,
    pub table_rows: u64,
    pub bytes_written: u64,
}
pub fn render(input: IrStream, out: &mut dyn std::io::Write) -> Result<RenderStats, RenderError>;
```

**Коды выхода CLI:**

| Код | Значение |
|---|---|
| 0 | успех |
| 1 | ошибка формата/неподдерживаемый формат/ошибка конфигурации или использования |
| 2 | ошибка I/O (нет файла, нет прав, ошибка чтения/записи) |
| 3 | частичный успех при нескольких входах (часть файлов не сконвертирована) |

### 2.4 Общие ограничения

- **Потоковость:** первый `IrEvent` должен появляться до чтения всего входа; рендерер пишет событие сразу, без накопления документа. Для `Reader`/stdin это проверяется инструментированным `Read`, для файлов — `mmap`/`BufReader`.
- **Backpressure:** между стадиями только bounded-каналы (`crossbeam-channel`, ёмкость по умолчанию `2 * threads.max(1)` событий). Медленный writer останавливает renderer/decoder; очередь не растёт неограниченно.
- **`--threads 1`:** полностью однопоточный режим без создания rayon-пула. `--threads N` использует rayon-пул на N потоков; порядок событий сохраняется через индексы/пересборку по индексу.
- **Логи:** Markdown — только stdout (или выходной файл). Диагностика, предупреждения, ошибки — только stderr. `oryamd-core` не инициализирует глобальный tracing-subscriber; это делает только CLI.
- **Ошибки декодера:** декодер не паникует; повреждённый блок превращается в `BlockKind::Paragraph`/`Unknown` с сохранением исходного текста и предупреждением (WARN), а не в падение всего файла. Неустранимая ошибка формата возвращает `DecodeError`.
- **Вывод:** GFM; экранирование не удаляет исходные символы; `TableChunk` одной таблицы склеиваются без разрыва таблицы; пустой документ даёт пустой вывод.

### 2.5 Инвариант сохранности символов (точное определение)

1. **Источник → IR.** Для txt: каждый непробельный символ исходного текста присутствует в IR — в `Span::Text`/`Code`/`Unknown.raw` либо в аннотациях (`original_marker`, `source_syntax`), если символ был частью распознанной структурной разметки (маркер списка, подчёркивание заголовка, разделитель таблицы). Для csv: сохраняются все значения ячеек (кроме структурных запятых/кавычек CSV; кавычки экранирования считаются синтаксисом). Для html: сохраняются все декодированные текстовые символы, `href` ссылок и `alt` изображений; теги и `script/style` — разметка/не контент.
2. **IR → Markdown.** Каждый непробельный символ из `Span::Text`, `Span::Code`, `Unknown.raw` и текста `CodeBlock` встречается в итоговом Markdown в том же порядке как подпоследовательность (экранирующие `\` и генерируемая Markdown-разметка могут добавлять символы, но не удалять исходные).
3. Property-тест проверяет оба инварианта; для структурных маркеров дополнительно проверяется наличие исходного варианта в аннотации. Побайтовое равенство «вход без пробелов == выход без пробелов» **не используется** — оно несовместимо с генерацией Markdown-разметки.

---

## 3. E1 — Ядро конвейера

### 3.1 E1-1 Workspace scaffold

**Зависит от:** нет.
**Источники:** ARCHITECT.md §3, §13; BACKLOG E1-1.

**Задание:** создай Cargo-workspace из §2.2 с пятью crate-ами и общими настройками.

**Требования:**
1. Корневой `Cargo.toml`: `[workspace]`, `resolver = "2"`, общие `[workspace.dependencies]`, `[workspace.lints.rust]`, `[workspace.lints.clippy]`; единая версия `0.1.0`, edition 2021.
2. `rust-toolchain.toml`: стабильный канал с `rustfmt` и `clippy`; зафиксируй MSRV в README/`Cargo.toml` (не ниже 1.75).
3. Каждый crate — библиотека/бинарь с `#![forbid(unsafe_code)]` (кроме точечного разрешения `mmap` в `oryamd-core::source`, см. §2.1; `oryamd-core` использует `#![deny(unsafe_code)]`, чтобы `#[allow(unsafe_code)]` работал). Тестовый counting allocator — единственное исключение вне библиотечных путей, см. уточнение BF-12 в §2.1.
4. `oryamd-tabular` — компилируемая заглушка с документацией, что JSON/XML-маппер относится к BETA; публичных «мёртвых» API не добавляй.
5. `oryamd-cli` — минимальный бинарь `oryamd` с `clap`, пока печатающий `--help`; логика появится в 6.1.
6. Не создавай `oryamd-ffi`, `oryamd-jni`, `oryamd-py`, `oryamd-napi`, `oryamd-ui` и упаковку — это последующие стадии.
7. Тесты: smoke-тест на каждый crate; `cargo check/test/clippy` проходят на пустом скелете.

**Приёмка:** `cargo check --workspace`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check` — без ошибок.

---

### 3.2 E1-2 / E1-3 IR и потоковый контракт

**Зависит от:** 3.1.
**Источники:** ADR-0001, ADR-0002; ARCHITECT.md §4, §5.2; BACKLOG E1-2, E1-3.

**Задание:** реализуй типы §2.3 в `oryamd-core::ir`, `oryamd-core::options`, `oryamd-core::source` (без mmap-реализации — она в 3.4) и `oryamd-core::error` (базовые типы ошибок).

**Требования:**
1. Точные поля и варианты из §2.3; `Block`/`Span`/`ListItem`/`BlockKind`/`TableChunk`/`IrEvent` — `Clone + Debug + PartialEq`; `IrEvent` и `IrStream` — `Send`.
2. `Annotations = BTreeMap<String, AnnotationValue>`; ключи аннотаций — константы в модуле `ir` (`pub const ANNOTATION_ORIGINAL_MARKER: &str = ...` и т.д.).
3. Конструкторы: `Block::new(kind, source)`, `Block::with_annotations(kind, source, annotations)`, `TableChunk::validate()` (проверяет `is_first/is_last`, длины `align`/строк, непустой `rows` при `is_first == is_last` — по согласованным правилам), `IrEvent::is_table_boundary()`.
4. `TableChunk` — единственный способ потоково отдавать большие таблицы; `BlockKind::Table` остаётся для небольших/тестовых таблиц. Правила склейки: одинаковый `table_id`; `is_first` только у первого чанка; `is_last` только у последнего; `header`/`align` повторяются в каждом чанке и обязаны совпадать; `table_id` назначается детерминированно в порядке появления таблиц (0, 1, 2, ...).
5. `TableChunk::validate()` возвращает `Result<(), DecodeError>`; рендерер обязан проверять протокол чанков.
6. `ConvertOptions::validate()`: `threads >= 1`, `--selector` допустим только в режиме HTML (проверка после детекции формата), `Format`/`OutputTarget` согласованы.
7. Тесты:
   - конструирование всех вариантов `BlockKind`/`Span`/`Align`/`SourceKind` (golden-покрытие enum);
   - детерминированный порядок обхода `Annotations` (BTreeMap);
   - `TableChunk::validate()` принимает корректную последовательность и отклоняет: пропущенный `is_first`, повторный `is_first`, несовпадение header/align, события после `is_last`;
   - `ConvertOptions::validate()` отклоняет `threads = 0`.
8. Никаких `unsafe` и `HashMap`.

**Приёмка:** unit-тесты из п. 7 проходят; публичные типы документированы.

---

### 3.3 E1-5 GFM-рендерер

**Зависит от:** 3.2.
**Источники:** ADR-0001; ARCHITECT.md §9; BACKLOG E1-5.

**Задание:** реализуй `oryamd-core::render::render(input: IrStream, out: &mut dyn Write) -> Result<RenderStats, RenderError>`.

**Требования:**
1. Потоковое потребление `IrEvent`: рендерер пишет каждый блок сразу, не собирает `Vec<Block>` и не буферизует весь документ. Никаких `flush()` у чужого writer; владелец writer (CLI) сам вызывает flush.
2. GFM:
   - заголовки `#`…`######`; уровень клампится в `1..=6`; `level == 0` трактуется как 1;
   - абзацы; экранирование спецсимволов `* _ | # < >` (и `\` перед ними) только там, где это нужно для сохранения текста; внутри ячеек таблиц `|` → `\|`; экранирование не удаляет исходные символы;
   - таблицы: шапка + строка-разделитель с выравниванием (`---`, `:---`, `:---:`, `---:`); `BlockKind::Table` и `TableChunk`; при пустой шапке/`has_header=false` выводится пустая строка заголовка из пустых ячеек и разделитель, затем все строки данных;
   - `TableChunk`: валидировать протокол (`table_id`, `is_first`, `is_last`, совпадение `header`/`align`); шапку печатать только при `is_first`; между чанками одной таблицы не вставлять пустую строку и повторную шапку; до первой и после последней — ровно одна пустая строка;
   - списки: `- ` для маркированных, `{n}. ` для нумерованных (нумерация от `start` с шагом 1), task-листы `- [ ] ` / `- [x] `; отступ вложенности — 2 пробела на уровень `depth`; вложенные блоки внутри `ListItem.blocks` рендерятся с тем же отступом;
   - `CodeBlock`: ограда из обратных кавычек длиннее максимальной серии обратных кавычек в тексте (минимум 3), язык после открывающей ограды; текст внутри сохраняется без изменений (кроме нормализации перевода строк к LF); закрывающая ограда на отдельной строке;
   - `Quote`: каждая строка с префиксом `> `; `Rule`: `---`; `Image`: `![alt](src)`; `Unknown`: `raw` выводится дословно (без экранирования и без потерь), `hint` в вывод не попадает;
   - пустой документ → пустой вывод; непустой вывод заканчивается ровно одним `\n`; блоки разделяются одной пустой строкой; переводы строк только `\n`.
3. `RenderStats` считает блоки, таблицы, строки таблиц и записанные байты детерминированно.
4. Ошибки протокола `TableChunk` и ошибки записи возвращают `RenderError` (не паника).
5. Тесты:
   - golden-рендер всех вариантов `BlockKind` и `Span` (включая все `Align`, вложенные списки, task-листы, code block с ``` внутри, quote, image, unknown);
   - многократный `TableChunk` с 3+ чанками даёт тот же выход, что эквивалентная `BlockKind::Table`; проверка `is_first/is_last` и ошибок протокола;
   - экранирование: символы `* _ | # < > \` и `\|` в ячейках присутствуют в выходе как подпоследовательность, таблица не ломается;
   - property-тест «IR → Markdown» по §2.5 на сгенерированных блоках;
   - рендер ленив: при подаче первого события writer получает байты до появления второго (используй инструментированный writer/канал);
   - пустой документ и документ только из `Rule`/`Unknown`.

**Приёмка:** тесты п. 5 проходят; `render` не хранит более одного события + константных буферов.

---

### 3.4 E1-4 / E1-7 ByteSource, кодировки и формат-детектор

**Зависит от:** 3.2.
**Источники:** ADR-0002, ADR-0003; ARCHITECT.md §5.2, §6, §14; BACKLOG E1-4 (reader-часть), E1-7.

**Задание:** реализуй `oryamd-core::source` (mmap/BufReader/Cursor, `read_head`) и общий модуль `oryamd-decoders::encoding` + `detect_format`/`DecoderRegistry`.

> Уточнение (BF-09): сигнатуры HTML/CSV проверяются по ASCII-совместимым байтам
> без требования валидного UTF-8 (Windows-1251 без BOM определяется по содержимому
> при неверном расширении); при BOM образец декодируется с снятием BOM. Бинарные
> входы отклоняются и с BOM, и без него (NUL / >10% C0-контролей в исходных или
> декодированных байтах, либо >10% U+FFFD после декодирования BOM-образца).
> Пустой файл не имеет сигнатур и следует расширению: `.txt` или без расширения →
> `Txt`, `.csv` → `Csv`, `.html`/`.htm` → `Html`, любое другое расширение (включая
> `.bin`) → `Unsupported`; это сохраняет пустые golden-кейсы CSV/HTML при
> `Format::Auto`.

**Требования:**
1. `ByteSource::from_path`: для обычного файла — `memmap2` (если файл не пустой; пустой файл — `Cursor(Vec::new())`), отображение хранится как `Cursor<memmap2::Mmap>`; при ошибке mmap — fallback на `BufReader` с `buffer_bytes`; `from_reader` заворачивает в `BufReader` с `buffer_bytes` (1–8 МиБ) и внутренним `PeekRead`-префиксом; `from_cursor` — `Cursor<Vec<u8>>`.
2. `read_head(n)` возвращает до `n` байт, не теряя их для последующего `Read` (для `Reader` — replay-префикс внутри реализации `PeekRead`; повторные вызовы идемпотентны, в том числе после частичного `Read`). `n` ограничен `HEAD_SNIFF_BYTES` при детекции формата; для определения кодировки допускается отдельное чтение образца ≤ 64 КиБ через тот же буфер.
3. `ByteSource` реализует `Read + Send`; ошибки чтения — `IoError` (не panic); тест на файл нулевого размера, отсутствующий файл (IoError), permission-denied (если воспроизводимо в тесте — игнорируй по ОС).
4. `oryamd-decoders::encoding`:
   - определение кодировки: BOM UTF-8/UTF-16LE/UTF-16BE → `chardetng::EncodingDetector` по образцу ≤ 64 КиБ → fallback UTF-8;
   - поддержка `EncodingChoice::Auto|Utf8|Utf16Le|Utf16Be|Windows1251`; неизвестная/неподдерживаемая кодировка — `DecodeError::Format`;
   - потоковое декодирование через `encoding_rs::Decoder` без загрузки всего файла; некорректные байты → U+FFFD + однотипное WARN-предупреждение (не спамить на каждый байт; достаточно счётчика/агрегации в предупреждении);
   - общий API для TXT/CSV/HTML: `decode_to_utf8(reader, encoding, on_warning) -> impl Read + Send` или эквивалент; публично документировать.
5. `detect_format(registry, path, head)`:
   - приоритет: сильные сигнатуры содержимого (BOM/HTML-разметка/валидная CSV-структура) → расширение файла → эвристика TXT; при противоречии расширения и содержимого побеждает содержимое (документируется);
   - HTML: `<!doctype html`, `<html`, ведущие теги `h1`–`h6`/`table`/`ul`/`ol`/`pre`/`p` (без учёта регистра/пробелов);
   - CSV: ≥ 2 непустых записей с одинаковым числом полей ≥ 2 при одном из разделителей `,`/`\t`/`;` (без учёта кавычек — см. 4.2);
   - TXT: всё остальное не-бинарное; бинарные файлы/неизвестное расширение без сигнатур → `DecodeError::Unsupported`;
   - пустой файл: `Txt` (пустой вывод) при расширении `.txt` или без расширения; иначе Unsupported по расширению;
   - `Decoder::sniff` каждого декодера согласован с `detect_format`; реестр содержит ровно `TxtDecoder`, `CsvDecoder`, `HtmlDecoder` (id: `"txt"`, `"csv"`, `"html"`).
6. Тесты: файл/Reader/Cursor; `read_head` не теряет байты; mmap fallback; BOM/UTF-16/Windows-1251; HTML/CSV/TXT с верным и неверным расширением; пустой/бинарный файл; BOM + HTML; детерминированный результат при неоднозначности.

**Приёмка:** unit-тесты на все пункты; `cargo clippy` без предупреждений; `unsafe` только в изолированном mmap-хелпере.

---

### 3.5 E1-4 / E1-6 Конвейер, backpressure, многопоточность

**Зависит от:** 3.2, 3.3, 3.4.
**Источники:** ADR-0002, ARCHITECT.md §5, §13; BACKLOG E1-4, E1-6.

**Задание:** реализуй оркестрацию конвейера и примитивы параллельной обработки в `oryamd-core::pipeline` (+ сквозной тест в `oryamd-cli`/integration-тесте).

**Требования:**
1. Стадии: `source → format detect → decoder → detector → renderer → writer`. Декодер и детектор подключаются через переданные функции/трейты; зависимости crate не должны быть циклическими (`oryamd-core` не зависит от `oryamd-decoders`/`oryamd-detect`).
2. Между стадиями — bounded-каналы `crossbeam-channel`; ёмкость по умолчанию `2 * threads.max(1)` событий; `send` блокируется при заполнении — backpressure; writer однопоточный, обёрнут в `BufWriter` (≥ 1 МиБ) в CLI.
3. Память O(текущего события/чанка), не O(файла): запрещено `collect()` всего потока; в канале одновременно не более ёмкости событий; `TableChunk` ≤ констант §2.3.
4. Параллелизм:
   - `threads == 1`: без rayon-пула, все стадии в текущем потоке/без пула worker-ов; полностью детерминированный режим;
   - `threads > 1`: rayon `ThreadPool` с `num_threads(threads)`; независимые единицы (пакеты строк/чанки для анализа/рендера) могут обрабатываться параллельно, но порядок событий восстанавливается по индексу (indexed-итераторы/пересборка по индексу); запрещено `par_bridge()` без восстановления порядка;
   - `threads == 0` — `ConfigError`.
5. Перекрытие стадий: рендерер начинает писать до исчерпания входа; тест с инструментированным источником, который отдаёт первый блок, ждёт сигнала от writer и только потом отдаёт второй (без deadlock; таймаут теста).
6. Ошибки: фатальная ошибка декодера/рендерера останавливает конвейер и возвращает ошибку; writer не остаётся висеть; каналы закрываются; фоновые потоки завершаются (join).
7. Тесты:
   - `threads=1` vs `threads=4` на одном входе — побайтово одинаковый выход;
   - backpressure: медленный writer + канал малой ёмкости не приводит к росту числа одновременно зафиксированных событий (счётчик в тестовом producer/consumer);
   - перекрытие стадий (п. 5);
   - ошибка в середине потока корректно прерывает конвейер;
   - отмена/обрыв не оставляет работающих потоков (проверка завершения теста).

**Приёмка:** тесты п. 7 проходят без `sleep`-гонок (используй каналы/барьеры); `--threads` прокидывается из `ConvertOptions`.

---

### 3.6 Обработка ошибок и минимальное логирование

**Зависит от:** 3.1–3.5.
**Источники:** ARCHITECT.md §14, §16.1 (только базовые принципы; событийная модель — BETA/ADR-0009).

**Задание:** оформи error-модель и минимальный logging-контракт для MVP.

**Требования:**
1. `oryamd-core::error` (или модули ошибок в crate-ах, реэкспорт из core): `FormatError`, `IoError`, `Unsupported`, `ConfigError`, `DecodeError`, `RenderError`, `PipelineError` на `thiserror`; у ошибок есть машиночитаемый код/вариант и человекочитаемое сообщение; цепочка `source()` сохраняется.
2. Маппинг в коды выхода: `FormatError`/`Unsupported`/`ConfigError` → 1; `IoError` → 2; частичный успех CLI → 3; успех → 0.
3. Декодеры/детектор/рендерер не паникуют на повреждённом входе: запрещены `unwrap`/`expect`/индексация срезов без проверки для входных данных; повреждённый блок → `Paragraph`/`Unknown` с сохранением исходного текста + WARN; фатальная ошибка → `DecodeError`.
4. Логирование: `tracing` в библиотеках без инициализации subscriber; CLI инициализирует `tracing-subscriber` в stderr; уровень через `ORYAMD_LOG` (по умолчанию `info`), WARN при восстановлении/пропусках, INFO — начало/итог файла, DEBUG — детали детекции; никогда не писать логи в stdout; не логировать содержимое документа целиком (фрагменты ≤ 200 байт на DEBUG).
5. Тесты:
   - маппинг ошибок в коды выхода;
   - случайные/обрезанные байты для txt/csv/html не вызывают panic (proptest или перебор усечённых входов);
   - `source()`-цепочка не теряется в `PipelineError`;
   - CLI-тест: при WARN/ошибке stdout остаётся чистым Markdown (или пустым), сообщение уходит в stderr.

**Приёмка:** тесты проходят; `cargo clippy -D warnings`; в `oryamd-core` нет инициализации глобального subscriber.

---

## 4. E2 — Декодеры простых форматов

### 4.1 E2-1 Декодер TXT

**Зависит от:** 3.2, 3.4, 3.6.
**Источники:** ADR-0001, ADR-0002; ARCHITECT.md §5.2, §6; BACKLOG E2-1.

**Задание:** реализуй `TxtDecoder` (`id = "txt"`).

**Требования:**
1. `sniff`: расширение `.txt`/`None` с не-бинарным содержимым; BOM/UTF-16 — не признак HTML/CSV; не перехватывать `.csv`/`.html` при явном расширении.
2. Декодирование через общий encoding-хелпер: UTF-8, UTF-16LE/BE, Windows-1251, авто-детекция; BOM снимается; CRLF/CR нормализуются к LF (пробельные символы можно менять, непробельные — нельзя).
3. Чтение потоковое по строкам; группировка в абзацы по пустым строкам (строка, где нет непробельных символов). Внутри абзаца строки соединяются `\n` (исходный текст не искажается; ведущие пробелы сохраняются — они нужны детектору списков).
4. Каждый абзац — `Block { kind: BlockKind::Paragraph { spans: vec![Span::Text(text)] }, source: SourceKind::Raw, annotations: {} }`. Декодер не детектирует заголовки/списки/таблицы — это работа `oryamd-detect`.
5. Абзацный буфер ограничен `PARAGRAPH_MAX_BYTES`; при превышении абзац отдаётся частями на границе строки, а если строка длиннее лимита — на границе UTF-8 символа; никогда не разрывать многобайтовый символ; память O(буфера).
6. Ленивость: первый блок отдаётся до чтения всего входа. Пустой вход → пустой поток; вход только из пробелов/пустых строк → пустой поток (или отсутствие блоков); не терять непробельные символы.
7. Ошибки декодирования: замена на U+FFFD + WARN (агрегированно), не паника; фатальная ошибка I/O → `DecodeError::Io`.
8. Тесты: обычный текст, несколько абзацев, CRLF, UTF-16LE/BE с BOM, Windows-1251 без BOM, невалидные байты, пустой файл, абзац > лимита (многострочный и одна длинная строка), ленивый инструментированный `Read`, сохранность символов (§2.5).

**Приёмка:** все тесты п. 8; декодер не читает файл целиком до первого события.

---

### 4.2 E2-2 Декодер CSV

**Зависит от:** 3.2, 3.4, 3.6.
**Источники:** ADR-0001, ADR-0002, ADR-0003; ARCHITECT.md §5.2, §6; BACKLOG E2-2.

**Задание:** реализуй `CsvDecoder` (`id = "csv"`).

**Требования:**
1. `sniff`: расширение `.csv` или содержимое с ≥ 2 непустыми записями и одинаковым числом полей ≥ 2 при разделителе `,`, `\t` или `;`.
2. Кодировка — через общий encoding-хелпер (BOM/UTF-8/UTF-16/Windows-1251); авто-детекция; ошибки декодирования → U+FFFD + WARN.
3. `csv` crate в streaming-режиме: `ReaderBuilder` с `has_headers(false)`, `flexible(true)`, quote `"` и escaped `""`; **не** использовать `'` и `` ` `` как кавычки по умолчанию. Разделитель определяется sniffing по первым 10 логическим записям (или по образцу), tie-break фиксирован: `,` → `;` → `\t`.
4. Первая запись — header таблицы; пустой CSV → пустой поток. Каждая ячейка — `Span::Text(значение)`; пустая ячейка → `Span::Text("")`. Содержимое ячейки (включая переводы строк внутри кавычек и экранированные кавычки) сохраняется.
5. Результат — только `TableChunk` с `source: SourceKind::Native`, `table_id = 0` (CSV — одна таблица), `align = vec![Align::None; header.len()]`; `header` и `align` повторяются в каждом чанке; `is_first` только у первого, `is_last` только у последнего. Чанк накапливает строки до `table_chunk_rows`/`table_chunk_bytes`; для корректного `is_last` допускается удерживать один чанк/одну строку lookahead. Пустой `rows` допустим только в единственном чанке при наличии только header.
6. Ragged rows: короткая строка дополняется пустыми ячейками до ширины header; строка длиннее header — WARN + лишние значения добавляются в последнюю ячейку через пробел (символы не теряются), без изменения числа колонок. Если `header.len() > MAX_COLUMNS` или ширина таблицы превышает `MAX_COLUMNS` — `DecodeError::Format` с понятным сообщением.
7. Ошибки парсинга CSV — `DecodeError::Format` (без частично записанного файла); пустые строки в конце/внутри не создают фантомных строк сверх правил csv crate (задокументируй поведение и покрой тестом).
8. Ленивость и память: не читать весь файл; один тест на большой синтетический поток с ограниченным `Read`/счётчиком памяти.
9. Тесты: разделители `, \t ;`; кавычки с разделителем/переводом строки/`""`; header + строки; пустой CSV; только header; пустые ячейки; ragged short/long; BOM/UTF-16/Windows-1251; `table_chunk_rows=2` даёт несколько чанков и рендерится как одна таблица; > MAX_COLUMNS → ошибка; сохранность значений ячеек (§2.5).

**Приёмка:** тесты п. 9; первый `IrEvent` появляется до чтения всего входа.

---

### 4.3 E2-3 Декодер HTML

**Зависит от:** 3.2, 3.4, 3.6.
**Источники:** ADR-0001, ADR-0002; ARCHITECT.md §5.2, §6; BACKLOG E2-3.

**Задание:** реализуй `HtmlDecoder` (`id = "html"`).

**Требования:**
1. `sniff`: расширение `.html`/`.htm` или содержимое с `<!doctype html`, `<html`, либо ведущими структурными тегами (`h1`–`h6`, `table`, `ul`, `ol`, `pre`, `p`, `head`, `body`), без учёта регистра.
2. Парсинг потоковый, **без полного DOM**: используй `html5ever::tokenizer` (или `lol_html`), стек открытых элементов; память O(текущего чанка/глубины стека), глубина ограничена разумным лимитом (например 256; превышение → ошибка/безопасное завершение с WARN). `scraper`/построение DOM всего документа запрещены.
3. Поддержка:
   - `h1`–`h6` → `Heading { level }` (Native);
   - `p`, `div` и текстовые блоки → `Paragraph` (SourceKind::Raw, чтобы детектор мог работать; при явном `p` можно Native? зафиксируй единообразно: текст внутри `p`-`Paragraph` с `SourceKind::Native`? Нет — для HTML нативная структура абзаца не мешает: `p` → Native `Paragraph`, прочий текст → Raw `Paragraph`; запрещено, чтобы детектор ломал нативные заголовки);
   - `strong`/`b` → `Bold`, `em`/`i` → `Italic`, `code` → `Code`, `a` → `Link { href }`, `img` → `Image { src, alt }`;
   - `ul`/`ol`/`li` → `List` с `ListItem.depth`, `task` по `[ ]`/`[x]` (для HTML достаточно маркеров/нумерации; вложенность по стеку);
   - `pre`/`code` → `CodeBlock { lang, text }` для `pre` (язык из `class="language-..."` при наличии), `code` вне `pre` → `Code` span;
   - `table` → нативная таблица через `TableChunk` (`SourceKind::Native`), строки `<tr>`, ячейки `<th>/<td>`; шапка: `<thead>`/первая строка с `<th>`; если шапки нет — первая `<tr>` становится header (GFM-требование), либо `header = []` + `annotations["has_header"] = false`; выбери один вариант и покрой тестом; `align` из `align` атрибута/`style` (только left/center/right), иначе `None`; `colspan`/`rowspan` сохраняются в `annotations["merged_cells"]`; строки выравниваются по максимальному числу колонок пустыми ячейками;
   - `blockquote` → `Quote`; `hr` → `Rule`; `br` → перенос строки/пробел по контексту;
   - `script`, `style`, `head` (кроме `title`? `title` можно игнорировать) не выводятся в контент; комментарии пропускаются;
   - неизвестные теги: обход детей без потери текста; если тег не распознан, содержимое не выбрасывается.
4. `--selector` (`DecodeCfg::html_selector`): поддерживается подмножество CSS: `tag`, `.class`, `#id`, `tag.class`, `tag#id` (составные через запятую не обязательны); селектор применяется потоково через стек тегов; выводятся только подходящие элементы в порядке документа (если несколько — подряд); неподдерживаемый селектор → `DecodeError::Config` (CLI код 1), селектор без совпадений → пустой поток + WARN (не ошибка).
5. Текст: HTML-сущности декодируются (`&amp;` → `&`); ASCII-пробельные серии в текстовых узлах схлопываются до одного пробела, пробелы на границах блоков обрезаются (непробельные символы не теряются); внутри `pre`/`code` пробелы сохраняются как есть (кроме нормализации CRLF→LF).
6. Ссылки не нормализуются (относительные `href` сохраняются как в разметке; base URL в MVP не поддерживается). `alt` изображения сохраняется; отсутствующий `alt` → пустая строка.
7. Потоковость таблиц и документа: большие таблицы отдаются `TableChunk` с лимитами §2.3; `table_id` монотонен; первый блок (например, `h1`) появляется до чтения всего HTML; тест с инструментированным `Read`.
8. Восстановление после ошибок: незакрытые теги/битая разметка не паника; на EOF стек закрывается детерминированно; ошибки токенизатора → WARN/`DecodeError::Format` по согласованной политике.
9. Тесты: все поддерживаемые теги; вложенные списки/task; таблица с `th`/без `th`; `colspan`; mixed content; сущности; `pre` с пробелами и ```; ссылки/картинки; selector (один/несколько/нет совпадений/неподдерживаемый); script/style; битый HTML; большой поток; сохранность текста/href/alt (§2.5).

**Приёмка:** тесты п. 9; отсутствие полного DOM (проверяется по потреблению памяти на синтетическом документе > 10 МиБ с ограниченным буфером); `cargo clippy` чист.

---

## 5. E3 — Эвристики v0

### 5.1 Координация детекторов `oryamd-detect::analyze`

**Зависит от:** 3.2, 3.5, 3.6.
**Источники:** ADR-0005 (tier 0/1), ARCHITECT.md §5.5, §7; BACKLOG E3-1…E3-3.

**Задание:** реализуй потоковый анализатор `analyze(input: IrStream, cfg: &DetectCfg) -> IrStream`, который применяет детекторы таблиц/списков/заголовков к `Raw`-блокам и сохраняет порядок/символы.

**Требования:**
1. Режимы:
   - `DetectMode::Off` — passthrough без изменений (кроме валидации/проброса ошибок);
   - `DetectMode::Auto` — обрабатываются только `Block` с `SourceKind::Raw` и `BlockKind::Paragraph`; `TableChunk`, `Native` и уже `Detected` блоки не изменяются;
   - `DetectMode::Force` — анализируются все `Block`-абзацы, включая `Native` (для отладки), с преобразованием в `Detected`; `TableChunk` не трогать.
2. Анализатор работает с ограниченным окном lookahead (не более 8 абзацев/строк или 1 МиБ текста в окне; при превышении — безопасный сброс окна с сохранением текста). Один большой `Raw`-абзац может быть разбит на последовательность: таблица/список/заголовок + остаток-абзац; остаток не теряется.
3. Порядок применения и приоритет (детерминированно): **таблица** (≥ 3 консистентных строк) → **список** (≥ 2 последовательных нумерованных пункта или маркированный список) → **заголовок** (одиночная короткая строка/подчёркивание/нумерация). Это устраняет конфликт «`1. Section` — заголовок или список»: одиночный `1. Section` → заголовок; два и более последовательных `1. ...`, `2. ...` → список. Конфликтующие правила зафиксируй в коде и тесте.
4. Каждый распознанный блок получает `SourceKind::Detected`, аннотации `confidence` (Float 0..1) и `rule` (Str); исходная структурная разметка (маркеры/подчёркивания/разделители) сохраняется в `original_marker`/`source_syntax`. Текст содержимого не искажается; меняется только структура.
5. Если блок не распознан — он остаётся `Paragraph` (`Raw` или `Native` как был) без потерь. `BlockKind::Unknown` не выбрасывается и не анализируется.
6. Детерминизм: результат не зависит от `--threads`; параллельный анализ окон/чанков (если используется rayon) обязан сохранять порядок; состояние детекторов не разделяется между потоками без синхронизации.
7. Lazy/streaming: вывод начинается до исчерпания входа; окно lookahead ограничено; на входе 100+ абзацев не накапливать весь документ (тест со счётчиком событий в канале/памяти).
8. Тесты:
   - `Off` возвращает поток без изменений; `Auto` не трогает `Native`/`TableChunk`; `Force` анализирует `Native`;
   - приоритеты таблица > список > заголовок; конфликт нумерации (одиночный vs серия);
   - разбиение одного Raw-абзаца на таблицу + остаток без потери текста;
   - `Unknown` и `Paragraph` без изменений;
   - ленивость/ограниченность окна;
   - property: текст до/после разбиения сохраняется по §2.5, `analyze(auto)` идемпотентен (`analyze(analyze(x)) == analyze(x)`).

**Приёмка:** тесты п. 8; ни один символ содержимого не теряется; результат детерминирован.

---

### 5.2 E3-1 Детектор заголовков

**Зависит от:** 5.1.
**Источники:** ARCHITECT.md §7.3; BACKLOG E3-1.

**Задание:** реализуй правила заголовков в `oryamd-detect::heading` (внутренний API; публичный вход — `analyze`).

**Требования:**
1. Строка-кандидат: `trim` длина в Unicode-символах `< 120` (не байтах), не пустая; не должна заканчиваться `.` — исключение: шаблон нумерации (`1.`, `1.2.`) допускается; не должна начинаться с маркера списка/быть строкой таблицы (после координации 5.1).
2. Правила:
   - подчёркивание: строка `X`, следующая строка только из `=` (уровень 1) или только из `-` (уровень 2), минимум 3 символа; подчёркивающая строка не выводится как текст, а сохраняется в `annotations["source_syntax"]`;
   - нумерация: `Глава N` (уровень 1), `N.` (уровень 1), `N.M.` (уровень 2), `N.M.K.` (уровень 3, клампится 1..=6); текст сохраняется полностью (включая номер);
   - одиночная короткая строка без завершающей точки: уверенный заголовок, если она является целым абзацем (одиночный `Raw`-абзац) или отделена пустой строкой; для одиночного предложения с точкой — не заголовок.
3. Confidence: детерминированная формула по правилам (например, подчёркивание 0.98, нумерованный 0.90, одиночная короткая строка 0.85; длинная/с точкой/подозрительная — ниже порога и не заголовок); порог принятия `>= 0.80`; ранний выход при уверенном правиле; формула и порог документируются и тестируются через `confidence >/ < 0.8`.
4. `confidence`/`rule` записываются в аннотации; `SourceKind::Detected`; `level` в `1..=6`.
5. Заголовок не должен «съедать» текст абзаца: если подчёркивание найдено в начале многострочного абзаца, заголовок — первые две строки, остальные строки — отдельный `Paragraph`; порядок сохраняется.
6. Не использовать `DocProfile` (ALPHA); статистика только локальная в пределах окна.
7. Тесты: `Introduction` + пустая строка → Heading; `This is content` без пустой строки/с точкой → Paragraph; `1. Section` одиночный → Heading level 1; `1.1. Sub` → level 2; `Глава 3` → level 1; `Title\n===` → level 1 + `source_syntax`; `Title\n---` → level 2; длинная строка (>120) → Paragraph; строка с точкой → Paragraph; list/table строки не заголовки; подчёркивание в многострочном абзаце сохраняет остаток; `--detect=off` не меняет; property-сохранность.

**Приёмка:** тесты п. 7; пример из старого документа с `"=== Section 2 ==="` не считается заголовком (это не подчёркивание под строкой).

---

### 5.3 E3-2 Детектор списков

**Зависит от:** 5.1.
**Источники:** ARCHITECT.md §7.2; BACKLOG E3-2; E6-6 (ALPHA — не реализовывать в MVP).

**Задание:** реализуй правила списков в `oryamd-detect::list`.

**Требования:**
1. Маркированные маркеры в начале строки (после ведущих пробелов): `•`, `—`, `-`, `*`, `▪`, `·` (и маркеры, эквивалентные им по ASCII-пробелам; учитывать только начало строки). Одиночный маркированный пункт — валидный список.
2. Упорядоченные: `1.`, `1)`, `а)`, `I.`, `§` и локализованные варианты; для `N.` одиночный пункт трактуется как заголовок (см. 5.1), список — при ≥ 2 последовательных пунктах; `1)`, `а)`, `I.`, `§` — список даже из одного пункта.
3. Уровень вложенности по величине ведущего отступа: таб = 4 пробела (детерминированно); нормировка на медианный шаг отступа **в пределах текущего окна списка** (не глобальный `DocProfile`); `depth` 0-based, максимум 255, клампится; вложенность сохраняется в `ListItem.depth`.
4. Checklist: после маркера `[ ]` → `task = Some(false)`, `[x]`/`[X]` → `task = Some(true)`; исходный маркер чекбокса/списка сохраняется в `annotations["original_marker"]`; пробелы после маркера — разделитель, не текст; текст пункта сохраняется.
5. Группировка: последовательные пункты одного типа (`ordered` отдельно от `unordered`) объединяются в один `BlockKind::List { ordered, start, items }`; `start` — первое число упорядоченного списка (если не число — 1); смена типа или разрыв пустой строкой/другим блоком закрывает список. Вложенные пункты остаются элементами того же списка с `depth > 0` (не отдельные списки).
6. **Склейка перенесённых строк** (строки без маркера продолжают пункт) — это ALPHA E6-6; в MVP её нет. Строки без маркера не выбрасываются: если они попали в тот же `Raw`-абзац, они остаются отдельным `Paragraph`/текстом после списка (либо сохраняются как есть), но не теряются. Явно задокументируй это ограничение в коде/README промпта.
7. Аннотации `confidence`/`rule`/`original_marker`; `SourceKind::Detected`; текст пунктов без маркеров сохраняется; маркеры не теряются (аннотация).
8. Тесты: все маркеры; вложенность пробелами и табами; `1.`/`1)`/`а)`/`I.`/`§`; checklist `[ ]`/`[x]`; одиночный `•` → список; одиночный `1.` → не список (заголовок); серия `1.`, `2.` → список; вложенный список остаётся одним `List` с `depth`; строка без маркера не теряется; пустой список не создаётся; `--detect=off` passthrough; property-сохранность.

**Приёмка:** тесты п. 8; комментарии/пример старого документа (`detections.len() == 2` с вложенным пунктом) не требуют отдельного списка для вложенного элемента.

---

### 5.4 E3-3 Детектор таблиц (tier 0/1)

**Зависит от:** 5.1.
**Источники:** ADR-0005, ARCHITECT.md §5.5, §7.1; BACKLOG E3-3.

**Задание:** реализуй детектор таблиц v0 в `oryamd-detect::table`.

**Требования:**
1. Кандидаты — строки `Raw`-абзацев (и разбиение одного абзаца на строки). Разделители: `|`, `\t`, `;`; поиск через `memchr` (tier 0). Строка-кандидат: ≥ 2 неэкранированных разделителей (для `|` учитывать `\|` как экранированный).
2. Таблица: ≥ 3 последовательных непустых строк-кандидатов с одинаковым числом колонок (tier 1, статистика в пределах локального окна; без `DocProfile`). Пустая строка или строка-не-кандидат закрывает таблицу; между двумя таблицами должен быть разделитель (абзац/пустая строка).
3. Pipe-separator строка вида `| --- | :---: |` (минимум 3 дефиса в ячейке) распознаётся, не считается строкой данных, сохраняется в `annotations["source_syntax"]`; выравнивание из `:` → `Align::{Left, Center, Right, None}`; первая строка перед separator становится header.
4. Шапка без separator: первая строка считается header, если она текстовая, а последующие строки содержат числа/даты в тех же колонках; иначе таблица без шапки: `header = Vec::new()`, `annotations["has_header"] = Some(Bool(false))`, все строки — данные. Псевдотаблица из 1 строки (и < 3 строк) остаётся `Paragraph` без изменений.
5. Ячейки: разделение по неэкранированному разделителю; `\|` внутри `|`-таблицы → `|` в тексте (экранирование сохранить/снять согласованно с сохранностью); пробелы по краям ячеек обрезаются (пробельные); смешанный контент (текст/пробелы/доп. разделители внутри ячейки) не теряет непробельные символы; пустая ячейка → пустой `Span::Text`.
6. Результат — `TableChunk` с `source: SourceKind::Detected`, `table_id` по порядку появления таблиц; строки чанкуются по `table_chunk_rows`/`table_chunk_bytes`; `header`/`align` повторяются; `annotations`: `confidence`, `rule`, `source_syntax` (если разметка была), `has_header`; `align` — вектор длины header/максимальной ширины; строки выравниваются пустыми ячейками до ширины таблицы.
7. Confidence: детерминированная формула (консистентность колонок/число строк/наличие separator); ранний выход при `>= 0.70`; порог и формула документируются; тест проверяет `confidence > 0.7` на явной таблице.
8. Tier 0/1 только: без кластеризации X-координат и без восстановления «рваных» сеток (ALPHA/BETA); без `DocProfile`.
9. Тесты: pipe-таблица с separator (4 строки входа → header + 2 data rows, separator не строка данных; align); TSV и `;`-таблица; таблица без шапки (числа); псевдотаблица 1 строка → Paragraph; 2 строки → Paragraph; разные колонки → не таблица; пустая строка разделяет две таблицы; `< 3` строк; экранированный `\|`; ячейки с пробелами/пустые; `table_chunk_rows` даёт несколько чанков; `source_syntax`/`has_header`; `confidence`; сохранность текста (§2.5).

**Приёмка:** тесты п. 9; separator-строка не попадает в `rows`; таблица из теста «Name/Age/City» даёт 3 колонки, 2 строки данных и confidence > 0.7.

---

## 6. E4 — CLI, golden-корпус, качество, CI

### 6.1 E4-1 CLI `convert`

**Зависит от:** 3.5, 3.6, 4.1–4.3, 5.1.
**Источники:** ARCHITECT.md §11, §14; BACKLOG E4-1.

**Задание:** реализуй команду `oryamd convert` в `oryamd-cli`.

**Требования:**
1. Синтаксис:
   ```text
   oryamd convert <input>... [-o <path>] [--format auto|txt|csv|html]
                  [--threads <N>] [--detect auto|force|off] [--selector <css>]
   ```
   `--threads` по умолчанию `available_parallelism().map(|n| n.get()).unwrap_or(1)`; `--format auto` по умолчанию; `--detect auto` по умолчанию.
2. Правила вывода:
   - один вход, без `-o` → stdout (Markdown);
   - один вход, `-o file` → файл `file`;
   - один вход, `-o dir` (существующий каталог) → `dir/<stem>.md`;
   - несколько входов: `-o` обязателен и должен быть существующим каталогом → каждый вход в `dir/<stem>.md`; без `-o` или `-o file` → ошибка конфигурации (код 1);
   - коллизии `<stem>.md` при нескольких входах → ошибка конфигурации (код 1); каталоги-входы в MVP не поддерживаются (ошибка `Unsupported`/код 1); `--selector` при не-HTML формате → ошибка конфигурации (код 1); `--threads 0` → ошибка конфигурации (код 1).
3. Запись результата: Markdown — только stdout или выходной файл; для файла использовать временный файл в том же каталоге + rename по успеху; при ошибке временный файл удалить (не оставлять «полуконвертированный» итоговый файл). Перезапись существующего выходного файла разрешена; тест на отсутствие temp при ошибке.
4. Ошибки и коды: 0 — все входы успешны; 1 — формат/Unsupported/ConfigError/usage (clap-ошибки обрабатывать как код 1); 2 — IoError; 3 — несколько входов, часть успешна, часть нет. При одном входе — 1/2 по причине. Сообщения об ошибках — в stderr; краткий итог по файлам — в stderr (INFO/WARN), не в stdout.
5. Обработка: `ConvertOptions::validate()`, `detect_format`, выбор декодера, `analyze`, `render`; `tracing-subscriber` инициализируется только в CLI, пишет в stderr; уровень из `ORYAMD_LOG` (по умолчанию `info`); логи не смешиваются с Markdown.
6. Тесты (интеграционные, `assert_cmd` + `tempfile`):
   - успешная конвертация txt/csv/html в stdout и в файл (код 0, stdout содержит ожидаемый Markdown, stderr — логи);
   - несуществующий файл → код **2** (не 1); неизвестный/бинарный формат → код 1; неизвестный `--format`/`--threads 0`/неверный `-o` → код 1;
   - несколько входов в существующий каталог: все успешны → 0; один битый + один успешный → 3; файлы созданы только для успешных, временных файлов нет;
   - `--threads 1` vs `--threads 4` на одинаковых входах → побайтово одинаковый stdout;
   - `--detect=off` не детектирует структуру; `--selector` работает только для HTML;
   - `--format txt` для `.csv` принудительно использует TXT-декодер; `--format auto` определяет формат по содержимому.

**Приёмка:** тесты п. 6; бинарь `oryamd` собирается; `cargo test --workspace` зелёный.

---

### 6.2 E4-5 CLI `formats` (P2)

**Зависит от:** 4.1–4.3, 6.1.
**Источники:** ARCHITECT.md §11; BACKLOG E4-5.

**Задание:** добавь subcommand `oryamd formats`: печатает список поддерживаемых форматов MVP (`txt`, `csv`, `html`) и их расширения/описание в stdout, завершается кодом 0; без логов в stdout; не падает без аргументов. Тест: содержит все три формата, exit 0, стабильный порядок строк.

---

### 6.3 E4-2 Golden-корпус v0 и метрика полноты таблиц

**Зависит от:** 4.1–4.3, 5.1, 6.1.
**Источники:** ROADMAP.md §2, §9; ARCHITECT.md §14, §17; BACKLOG E4-2.

**Задание:** создай `corpus/` и интеграционные тесты golden + метрик.

**Требования:**
1. Структура:
   ```text
   corpus/
     manifest.toml                 # список кейсов: id, format, encoding, size_class, categories
     txt/<case>.txt
     txt/<case>.golden.md
     txt/<case>.expected.tables.json   # только для кейсов с ожидаемыми таблицами
     csv/...
     html/...
   ```
   Sidecar `.expected.tables.json`: `{ "tables": [ { "header": ["..."], "rows": [["..."]] } ] }` в порядке появления таблиц; для таблицы без шапки `header: []`.
2. Корпус: **≥ 20 кейсов на каждый формат** (txt/csv/html, итого ≥ 60); матрица «формат × размер × кодировка»: малые (< 10 КиБ), средние (10 КиБ–1 МиБ) файлы; кодировки UTF-8, UTF-16LE/BE (BOM), Windows-1251 для txt/csv; UTF-8/Windows-1251 для html; включи CRLF, BOM, кириллицу, пустой файл, пробельный файл, длинные строки, битые/неполные данные (без падения), псевдотаблицы. Не коммить файлы > 1 МиБ — большие генерируй синтетически в тестах.
3. Обязательные категории: заголовки (обычные/нумерованные/подчёркнутые), списки (маркированные/нумерованные/вложенные/чекбоксы), таблицы pipe/TSV/`;`, таблица с separator и без, псевдотаблица, несколько таблиц через пустую строку; HTML: семантические теги, таблицы, ссылки/картинки, смешанный контент, selector-кейс (в отдельных тестах), malformed HTML; CSV: кавычки с разделителем/переводом строки/`""`, пустые ячейки, ragged, смена разделителя.
4. Golden-тест (`cargo test --test golden` или аналог): для каждого кейса конвертирует вход с `threads=1` и сравнивает с `.golden.md` **побайтово** (LF); при расхождении печатает unified diff и имя кейса; отсутствующий golden/вход — ошибка (не skip). Регенерация: `BLESS_GOLDEN=1 cargo test --test golden -- --nocapture` (или отдельная ignored-команда) перезаписывает `.golden.md`; в CI переменная запрещена; тест не должен зависеть от cwd (пути от `CARGO_MANIFEST_DIR`).
5. Метрика полноты таблиц:
   - для txt/csv-кейсов с `.expected.tables.json`: ожидаемые таблицы сопоставляются с фактическими таблицами IR/вывода в порядке появления (i-я ожидаемая ↔ i-я фактическая); если фактических меньше — пропущенные считаются несматченными;
   - ячейки: header (если есть) + строки; сравнение после `trim` и схлопывания пробельных серий; **полнота = число совпавших ячеек / общее число ожидаемых ячеек**; лишние строки/таблицы не увеличивают полноту (но выводятся в отчёте);
   - агрегат по txt/csv-корпусу; тест печатает отчёт `case → expected/matched cells` и `total completeness`; assert `total >= 0.70`; отчёт в формате, удобном для `$GITHUB_STEP_SUMMARY` (markdown/JSON строка).
6. Тесты: golden в обе стороны (изменение выхода ломает тест); метрика на синтетическом мини-наборе считает ожидаемое значение (unit-тест функции); отсутствие данных не приводит к молчаливому skip; `BLESS_GOLDEN=1` не используется в CI-тесте.

**Приёмка:** golden-тест проходит на созданном корпусе; метрика ≥ 0.70; корпус содержит ≥ 20 кейсов на формат.

---

### 6.4 E4-3 Property-тесты

**Зависит от:** 5.1, 6.1.
**Источники:** ROADMAP.md §2, §9; ARCHITECT.md §14; BACKLOG E4-3; §2.5.

**Задание:** добавь property-тесты (`proptest`) для инвариантов MVP.

**Требования:**
1. Генераторы (bounded size ≤ 16 КиБ):
   - произвольный текст (Unicode, кириллица, эмодзи/non-BMP, `* _ | # < > \`, пробелы/табы/CRLF/LF, маркеры списков, `===`/`---`, pipe/TSV/`;`-строки, кавычки);
   - наборы строк с заголовками/списками/таблицами/псевдотаблицами;
   - CSV-документы: ячейки с запятыми/кавычками/переводами строк/пустыми значениями, разные разделители;
   - HTML-фрагменты: известные теги, атрибуты href/alt, сущности, вложенные списки/таблицы, unknown-теги (не полный HTML-генератор; достаточно структурированных стратегий).
2. Свойства:
   - **source → IR:** по §2.5(1); для txt проверяются все непробельные символы текста; для csv — значения ячеек; для html — декодированный текст/href/alt; структурные маркеры должны быть в аннотациях;
   - **IR → Markdown:** по §2.5(2) — каждый непробельный символ `Span::Text`/`Code`/`Unknown.raw`/`CodeBlock.text` встречается в выводе как подпоследовательность;
   - **детерминизм:** повторный прогон `threads=1` и прогон `threads=4` дают побайтово одинаковый вывод;
   - **идемпотентность детектора:** `analyze(auto, analyze(auto, x))` равен `analyze(auto, x)` (по событиям/выводу);
   - **`--detect=off`:** структура не меняется, потери символов нет;
   - **порядок таблиц/колонок:** повторные прогоны и разные потоки дают одинаковый порядок.
3. Граничные случаи отдельными тестами: пустой вход; только пробелы; один символ; строка/абзац > лимита чанка; разрыв UTF-8 между буферами; BOM; CRLF; Windows-1251; обратные кавычки внутри `CodeBlock`; `|` внутри ячейки; `Unknown` с многострочным raw; битые CSV/HTML не паникуют.
4. Property-тесты не должны быть flaky/медленными: ограничить `proptest` (например, 128–256 кейсов), фиксированный seed при падении выводить; тяжёлые size-кейсы — отдельно `#[ignore]`.
5. Тесты должны реально вызывать публичный pipeline/IR, а не самодельные функции; упавшие кейсы должны минимализироваться proptest.

**Приёмка:** `cargo test` проходит; при искусственном удалении символа в рендере или аннотаций property-тест падает (проверить локально); все свойства п. 2 покрыты.

---

### 6.5 Синтетические бенчмарки и проверка памяти

**Зависит от:** 3.5, 6.1.
**Источники:** ROADMAP.md §2, §9, §13; ARCHITECT.md §13; BACKLOG E1-4, E4-2.

**Задание:** добавь criterion-бенчмарк и отдельный `#[ignore]` integration-тест для 1 ГиБ.

**Требования:**
1. Детерминированный генератор синтетического txt/csv: повторяющийся паттерн (строки с заголовками/списками/таблицами для txt; таблица с 10 колонками для csv); генерация в `tempfile` без хранения в памяти; файл 1 ГиБ создаётся потоково; параметры (размер) конфигурируемы.
2. `benches/throughput.rs` (criterion): замеры txt/csv/html на размерах 1 МиБ / 16 МиБ / 64 МиБ; вывод throughput (МиБ/с); без жёсткого assert; `cargo bench` запускается вручную/по расписанию.
3. `tests/large_file.rs` (`#[ignore]`, запуск `cargo test --release --test large_file -- --ignored --nocapture`):
   - генерирует/использует 1 ГиБ txt и 1 ГиБ csv (можно параметризовать env);
   - измеряет пиковую heap-аллокацию через counting `GlobalAlloc` (сброс счётчика перед конвертацией; в тестовом бинаре один тест или mutex, чтобы не смешивать измерения); mmap-страницы ОС не считаются heap; буферы чтения/записи входят в heap, поэтому порог — `64 МиБ` на весь heap конвертации (если буферы 4 МиБ + чанки 1 МиБ — запас есть);
   - assert: peak heap delta ≤ 64 МиБ; выходной файл существует, непустой; процесс завершается без panic;
   - дополнительно фиксирует throughput (печать, без assert; ориентир ≥ 100 МиБ/с для txt/csv на 1 ядре — справочно).
4. Тест перекрытия стадий из 3.5 может быть здесь или в core-тестах; тест backpressure — тоже.
5. Тест НЕ входит в обычный `cargo test` (только `--ignored`); в CI MVP не блокирует PR; документированная команда запуска — в README/PR-шаблоне. Benchmark-гейт (−10 %) — BETA, не реализовывать сейчас.
6. Тесты: генератор детерминирован (одинаковый размер/содержимое при одном seed); counting allocator корректно считает peak (unit-тест на синтетическом буфере, включая `alloc`/`realloc`/`dealloc`; все тесты бинаря сериализованы mutex-ом, чтобы фоновая аллокация test-harness не искажала измерения); отсутствие утечки потоков после конвертации (`conversion_joins_all_workers`: `Weak`-токен в `work`-хуке и `thread_local!`-guard с каналом завершения каждого воркера для `threads=1` и `threads=4`; rayon завершает потоки пула асинхронно после `ThreadPool::drop`, поэтому тест ждёт сигналы выхода потоков, а не мгновенного `join`).

**Приёмка:** обычный `cargo test` быстрый и зелёный; `cargo test --release --test large_file -- --ignored --nocapture` проходит на машине разработчика; memory assert ≤ 64 МиБ.

---

### 6.6 E4-4 CI

**Зависит от:** 6.1, 6.3, 6.4.
**Источники:** ROADMAP.md §2, §9; BACKLOG E4-4; ARCHITECT.md §14.

**Задание:** создай `.github/workflows/ci.yml` (и при необходимости вспомогательные workflow-файлы).

**Требования:**
1. Триггеры: `push` в основную ветку, `pull_request`; `concurrency` с отменой устаревших запусков; кэш cargo/registry.
2. Jobs:
   - **lint/format**: ubuntu-latest; `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`;
   - **test matrix**: windows-latest (msvc, x86_64), ubuntu-latest (gnu, x86_64), macos-latest (x86_64+arm64 или universal2): `cargo test --workspace`; сборка/проверка linux musl target (`x86_64-unknown-linux-musl`) — как минимум `cargo check`/`cargo build` с установленным target; macOS universal2 — собрать/проверить оба target при возможности (или документировать команду lipo в отдельной job и собирать universal2);
   - **corpus**: ubuntu-latest; `cargo test --workspace -- --nocapture` (golden + property + corpus metrics); захват вывода метрик в `$GITHUB_STEP_SUMMARY`; job падает при golden mismatch, падении property, полноте таблиц < 0.70; `BLESS_GOLDEN` не задаётся;
   - **coverage** (P1, опционально, если не замедляет): `cargo llvm-cov -p oryamd-core -p oryamd-detect -p oryamd-decoders --fail-under-lines 80`; при невозможности установить инструмент — документировать локальную команду и не ломать основной CI (но критерий §7 остаётся).
3. Зафиксируй версии actions (например `actions/checkout@v4`, `dtolnay/rust-toolchain@stable` или `actions-rust-lang/setup-rust-toolchain`), stable toolchain из `rust-toolchain.toml`; не использовать секреты для тестов; `cargo test` не должен требовать сеть после загрузки зависимостей.
4. Артефакты CI (логи/отчёт метрик) сохраняются через `actions/upload-artifact` только при необходимости; отчёт метрик — markdown в step summary.
5. Проверь YAML локально (синтаксис; при наличии `actionlint`/`yamllint` — запусти). Не запускай реальный GitHub Actions из локального окружения.
6. Тесты: локально выполнить те же команды, что в jobs (fmt/clippy/test/doc/coverage), убедиться, что они проходят; в workflow нет шагов, которые могут молча пропустить golden-тесты.

**Приёмка:** workflow синтаксически валиден; локальные эквиваленты команд проходят; corpus-job печатает метрики и падает при нарушении порогов.

---

### 6.7 Release-артефакты MVP (P2, после зелёного CI)

**Зависит от:** 6.6.
**Источники:** ROADMAP.md §2; ARCHITECT.md §12; BACKLOG E7-4 (не MVP), E9-7 (PROD).

**Задание:** подготовь release-workflow MVP: zip/tar.gz бинарники для Windows x64/msvc, Linux x64/gnu, macOS universal2 (x86_64+aarch64) и публикацию `oryamd-core` на crates.io.

**Требования:**
1. Используй `cargo-dist` (или эквивалентную конфигурацию) с включёнными тремя платформами; артефакты: `oryamd-x86_64-pc-windows-msvc.zip`, `oryamd-x86_64-unknown-linux-gnu.tar.gz`, `oryamd-universal2-apple-darwin.tar.gz` (имена по cargo-dist; в README описать).
2. Триггер — тег `v*`; сборка только после успешных тестов/линтеров; публикация crates.io только для `oryamd-core` (не публиковать CLI/заглушки без необходимости); токен — только через секрет CI, никогда не в файлах.
3. Не добавляй MSI/AppImage/deb/rpm/Docker/PyPI/npm/Maven — это BETA/PROD/EXTENDED-PROD.
4. Проверь конфигурацию на отсутствие абсолютных путей/секретов; добавь короткую документацию в README (если README уже есть — обнови раздел сборки/релиза, не создавай дублирующий документ). Не выполняй реальную публикацию.

**Приёмка:** конфиг/ workflow валидны; инструкция воспроизводима; публикация не запускается при обычном PR.

---

## 7. Критерии приёмки MVP

> Статус после BF-14: проверки из `AGENTS.md` и golden-корпус зелёные, полнота таблиц 1.0000
> (2129/2129 ячеек); 1 ГиБ release-тест: txt 2.0 MiB/s, peak heap 1 МиБ; csv 2.5 MiB/s, peak heap 3 МиБ.
> Локально недоступен `cargo-llvm-cov`; порог покрытия >80 % проверяется
> CI-джобом `coverage` (`cargo llvm-cov -p oryamd-core -p oryamd-detect -p oryamd-decoders --fail-under-lines 80`).

### 7.1 Технические критерии
- [x] **Память:** пиковая heap-аллокация при конвертации 1 ГиБ txt/csv ≤ 64 МиБ (тест §6.5), документ не загружается целиком.
- [x] **Потеря символов:** 0 по определению §2.5 (property-тест §6.4).
- [x] **Полнота таблиц:** ≥ 70 % на txt/csv-корпусе по метрике §6.3 (фактически 1.0000).
- [x] **Детерминизм:** повторный прогон и `--threads 1` vs `--threads N` побайтово совпадают; LF.
- [x] **Стриминг:** первый `IrEvent`/первый вывод появляются до конца чтения; стадии перекрываются; backpressure работает.
- [x] **Многопоточность:** `--threads 1` полностью однопоточный; `--threads N` не меняет порядок/вывод.
- [x] **Обработка ошибок:** декодеры не паникуют на битых входах; fallback с WARN; коды выхода 0/1/2/3 соответствуют §2.3.

### 7.2 Функциональные критерии
- [x] **Форматы:** txt, csv, html конвертируются в GFM без падений; поддержаны заявленные теги/структуры.
- [x] **Заголовки:** правила §5.2, confidence/аннотации, конфликты с списками разрешены по §5.1.
- [x] **Списки:** маркеры, нумерация, вложенность, checklist; склейка перенесённых строк отсутствует (ALPHA E6-6).
- [x] **Таблицы:** детектор tier 0/1 по §5.4; separator не строка данных; `TableChunk` стримится.
- [x] **CLI:** `oryamd convert` и `oryamd formats`; флаги `--format/--threads/--detect/--selector/-o`; stdout/stderr разделены.
- [x] **Golden-корпус:** ≥ 20 кейсов/формат; golden-тест проходит; регенерация только `BLESS_GOLDEN=1`.
- [x] **Property-тесты:** все свойства §6.4 проходят, включая граничные случаи.
- [x] **CI:** lint/format/doc + test matrix win/linux(gnu+musl)/macos + corpus metrics job; метрики в PR summary.

### 7.3 Качество кода
- [x] `cargo fmt --all --check` и `cargo clippy --workspace --all-targets -- -D warnings` — без ошибок.
- [x] Публичные API документированы; `cargo doc` с `RUSTDOCFLAGS="-D warnings"` проходит.
- [ ] Покрытие строк для `oryamd-core`, `oryamd-detect`, `oryamd-decoders` > 80 % (`cargo llvm-cov --fail-under-lines 80` или документированный эквивалент); если инструмент недоступен в CI — проверять локально и фиксировать в PR.
- [x] `unsafe` отсутствует, кроме двух изолированных `#[allow(unsafe_code)]` с safety-комментариями: mmap-хелпер в `oryamd-core::source` и тестовый counting `GlobalAlloc` в `crates/oryamd-cli/tests/large_file.rs` (BF-12); `#![forbid(unsafe_code)]` включён в остальных crate-ах.
- [x] Нет `todo!()`/`unimplemented!()`/`unwrap()` на входных данных; заглушка только `oryamd-tabular`.
- [x] Нет утечек потоков/незавершённых rayon-задач после ошибок (тесты §3.5).

---

## 8. Явно вне MVP

- ALPHA: `DocProfile`, confidence-merge, `--explain`, `--preset`, tier 2/XCluster, zip-xml, docx/xlsx, `--table-sensitivity`, `detect --explain` — см. [ALPHA-PROMPTS.md](ALPHA-PROMPTS.md).
- UI: Tauri, Simple/Advanced, auto-режим с пресетами/DocProfile — см. [UI-PROMPTS.md](UI-PROMPTS.md); UI-MVP стартует после ALPHA-пресетов.
- BETA: pdf/odt/epub/json/xml, batch (`--recursive`, `--parallel`, `--out-dir`), event-logging ADR-0009, `--strict`, `--json-on-error`, лимиты/флаги безопасности BETA.
- PROD/EXTENDED/FUTURE: FFI, упаковка MSI/AppImage/deb/rpm/Docker, PyPI/npm/Maven, fuzzing, `HttpStream`, OCR, WASM.
