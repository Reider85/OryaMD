# OryaMD — Архитектура конвертера документов в Markdown

> Конвертер **xls, docx, doc, xlsx, pdf, txt, odt, csv, rtf, epub, html → Markdown** на Rust.
> Автоматическое распознавание таблиц и списков, потоковая обработка файлов любого размера,
> максимальная скорость, поставка в виде exe / msi / Linux / macOS приложений и библиотек
> (cargo, maven, gradle, pip, npm), Docker-образ.

---

## 1. Цели и требования

| № | Требование | Решение |
|---|-----------|---------|
| 1 | Входные форматы: `xls, docx, doc, xlsx, pdf, txt, odt, csv, rtf, epub, html` | Плагинная система декодеров, по одному на формат |
| 2 | Выход: Markdown (CommonMark + GFM-таблицы) | Единый рендерер, разные профили (GFM / CommonMark / GitHub) |
| 3 | Автоопределение табличных элементов в тексте | Эвристический анализатор выравниваний/разделителей/сеток |
| 4 | Автоопределение списочных и заголовочных элементов | Эвристики маркеров, нумерации, уровней отступа |
| 5 | Разметка по структуре документа, если она есть, иначе автоматическая | Двухрежимный конвейер: `native-structure` → `heuristic-fallback` |
| 6 | Скорость | Rust, нулевые копирования, парсинг без аллокаций, параллелизм |
| 7 | Файлы любого размера, без полной загрузки в память | Стриминг: `BufReader`/`mmap`, чанкование, bounded-каналы, backpressure |
| 8 | Много потоков | `rayon` для независимых блоков + конвейер на `crossbeam-channel` |
| 9 | Поставка: exe, msi, Linux, macOS | CLI + библиотека, упаковка cargo-dist / WiX / AppImage / pkg |
| 10 | Библиотеки: cargo, maven/gradle, pip, npm | C-ABI ядро + JNI (Java), PyO3 (Python), napi-rs (Node) |
| 11 | Docker-образ | Multi-stage сборка, минимальный образ `distroless` |

---

## 2. Общая схема (high-level)

```
                        ┌──────────────────────────────────────────────────────┐
                        │                     oryamd-core                      │
 Файл / stdin / URL     │                                                      │
 ┌──────────────┐       │  ┌─────────┐   ┌──────────┐   ┌───────────┐   ┌────────────┐   ┌──────────┐
 │  Формат-     │ ────► │  │ Decoder │──►│    IR    │──►│ Heuristic │──►│  Markdown   │──►│  Writer  │───► .md / stdout
 │  детектор    │       │  │ (plugin)│   │ builder  │   │ analyzer  │   │  renderer   │   │ (stream) │
 └──────────────┘       │  └─────────┘   └──────────┘   └───────────┘   └────────────┘   └──────────┘
                        │       ▲              ▲              ▲
                        │       │              │              │
                        │  zip/ole/xml     native-structure   table/list/heading
                        │  снапперы        (при наличии)      детекторы
                        └──────────────────────────────────────────────────────┘
                                            ▲
                        ┌───────────────────┴────────────────────┐
                        │  oryamd-cli (exe)   oryamd-ffi (C ABI) │
                        │  JNI jar · PyO3 wheel · napi package   │
                        └────────────────────────────────────────┘
```

Ключевая идея: **все декодеры приводят любой формат к единому промежуточному
представлению (IR — Intermediate Representation)**. Анализ и рендеринг работают
только с IR и не знают о формате источника. Добавление нового формата = новый
декодер, остальной конвейер не меняется.

---

## 3. Workspace-структура (Cargo)

```
oryamd/
├── crates/
│   ├── oryamd-core/        # IR, конвейер, эвристики, рендерер (без I/O-зависимостей ОС)
│   ├── oryamd-decoders/    # Декодеры всех форматов (plugins)
│   ├── oryamd-detect/      # Автоопределение таблиц/списков/заголовков
│   ├── oryamd-ffi/         # C-ABI библиотека (liboryamd.so / .dylib / .dll)
│   ├── oryamd-jni/         # JNI-обёртка для Java (maven/gradle)
│   ├── oryamd-py/          # PyO3-обёртка (pip: maturin)
│   ├── oryamd-napi/        # napi-rs обёртка (npm)
│   └── oryamd-cli/         # CLI-приложение (exe-точка входа)
├── bindings/
│   ├── java/               # Maven/Gradle артефакт (jar + нативные либы)
│   ├── python/             # PyPI-пакет (maturin)
│   └── node/               # npm-пакет (napi-rs, prebuilt binaries)
├── packaging/
│   ├── wix/                # MSI (WiX Toolset)
│   ├── appimage/           # Linux AppImage
│   ├── deb-rpm/            # .deb / .rpm
│   ├── macos/              # .pkg / .dmg, universal2
│   └── docker/             # Dockerfile, distroless
└── .github/workflows/      # release-конвейер (cargo-dist + napi + maturin + jib)
```

---

## 4. Промежуточное представление (IR)

Единая модель документа. Все блоки хранятся в `Vec<Block>` (или стримятся
через `&mut dyn Iterator<Item = Block>` для гигантских документов).

```rust
pub enum Block {
    Heading   { level: u8, spans: Vec<Span> },
    Paragraph { spans: Vec<Span> },
    Table     { header: Vec<Span>, rows: Vec<Vec<Span>>, align: Vec<Align> },
    List      { ordered: bool, start: u32, items: Vec<ListItem> }, // вложенность в ListItem.depth
    CodeBlock { lang: Option<String>, text: String },
    Quote     { blocks: Vec<Block> },
    Rule,
    Image     { src: String, alt: String },
}

pub enum Span {
    Text(String),                       // обычный текст (escaping на рендере)
    Bold(Vec<Span>), Italic(Vec<Span>), Code(String),
    Link { href: String, spans: Vec<Span> },
}

pub struct ListItem { pub depth: u8, pub task: Option<bool>, pub blocks: Vec<Block> }
pub enum Align { None, Left, Center, Right }
```

Свойства IR:

* **Ленивость** — декодер отдаёт блоки по одному (`Iterator<Item = Block>`), рендерер
  начинает писать до того, как документ полностью распарсен. Память = O(размера
  текущего блока), а не O(размера файла).
* **Трассируемость** — каждый блок несёт `source: SourceKind { Native, Detected }`:
  была ли разметка взята из структуры исходного документа или определена эвристикой.
  Это позволяет CLI-флагу `--no-detect` отключать догадки.

---

## 5. Конвейер обработки (стриминг и многопоточность)

### 5.1 Стадии

```
source ──► detect format ──► Decoder (поток блоков) ──► Heuristic analyzer ──► Renderer ──► Writer
                 │                                    (только Detected-блоки)
                 └─ magic bytes + расширение + сниффер содержимого
```

### 5.2 Ограничение памяти — принцип «никогда не держи файл целиком»

| Уровень | Механизм |
|---------|----------|
| Чтение | `BufReader` с настраиваемым буфером (по умолч. 1–8 МиБ); для больших плоских файлов (`txt`, `csv`, `pdf`) — `memmap2` (mmap, страницы подгружаются ОС по требованию) |
| ZIP-форматы (`docx, xlsx, odt, epub`) | потоковое чтение записей ZIP (`zip` crate, `read_zipfile_from_stream`), XML — `quick-xml` в event-режиме без построения DOM |
| XLSX | `calamine` с ленивыми листами; строки читаются итератором, ячейки — `Cow<str>` |
| CSV | `csv` crate — настоящий streaming reader с настраиваемой ёмкостью |
| PDF | постраничный парсинг: страница → блоки → страница утилизируется; `pdf-extract`/собственный парсер объектов |
| Текст | чтение по строкам, группировка строк в абзацы, буфер абзацев фиксированного размера |
| Конвейер | bounded-каналы `crossbeam-channel` (ёмкость N блоков/чанков) → естественный **backpressure**: медленная стадия тормозит предыдущую, память не растёт |

### 5.3 Многопоточность

```
                    ┌── worker 1 (rayon) ─┐
 Reader ──► chan(N) ├── worker 2 (rayon) ─├── chan(N) ──► Renderer(1) ──► Writer(1)
                    └── worker k (rayon) ─┘
```

* **Что параллелится:** независимые единицы — страницы PDF, листы XLSX, чанки
  текстового файла, эвристический анализ блоков, конвертация многих файлов в batch-режиме.
* **Что НЕ параллелится:** порядок блоков сохраняется через
  `rayon::indexed`-итераторы / пересборку по индексу чанка — вывод детерминирован.
* `Writer` однопоточный и lock-free по входному каналу; запись в stdout/файл
  через `BufWriter`.
* Настраивается `--threads N` (по умолчанию `num_cpus`), режим `--threads 1`
  полностью однопоточный (детерминированный, минимум памяти).

### 5.4 Batch-режим

`oryamd convert ./dir --recursive --parallel 8` — файлы распределяются по воркерам
через `rayon`/`glob`; каждый файл обрабатывается своим конвейером, результаты
стримятся на диск. Именно здесь достигается наибольшая утилизация CPU.

---

## 6. Декодеры форматов (`oryamd-decoders`)

Каждый декодер реализует трейт:

```rust
pub trait Decoder {
    fn sniff(&self, head: &[u8; 512], ext: &str) -> bool;       // определение формата
    fn decode(&self, src: ByteSource, cfg: &DecodeCfg)
        -> Result<Box<dyn Iterator<Item = Block>>>;             // поток блоков
}
```

`ByteSource` — абстракция источника: `File(mmap)`, `BufReader<R>`, `Cursor`,
`HttpStream` — позволяет один и тот же декодер работать с файлом, stdin и сетью.

| Формат | Реализация (crates) | Особенности |
|--------|--------------------|-------------|
| **docx** | `zip` + `quick-xml` по `word/document.xml` | нативная структура: pStyle → Heading, нумерация → списки, `w:tbl` → Table |
| **xlsx** | `calamine` (ленивые листы) | лист → GFM-таблица; объединённые ячейки → дублирование значения + пометка |
| **xls** (biff) | `calamine` | аналогично xlsx |
| **odt** | `zip` + `quick-xml` (OpenDocument) | styles.xml для маппинга заголовков, `table:table` → Table |
| **epub** | `zip` + spine из OPF + HTML-декодер | главы в порядке spine; nav/TOC → заголовки |
| **html** | `html5ever`/`scraper`, дерево строится чанками | h1–h6, table, ul/ol, pre/code; `--selector` для фильтрации контента |
| **pdf** | постранично: `pdf-extract` / собственный лёгкий парсер | нативных таблиц в PDF нет → только эвристика; извлекаются координаты слов для детектора сеток |
| **txt** | `encoding_rs` + `chardetng` (детект кодировки), чтение по строкам | только эвристики |
| **csv** | `csv` crate (streaming, sniffing delimiter) | первая строка → header; авто-детект разделителя/кавычек |
| **rtf** | `rtf-parser`-подобный токенизатор | группы → стили; таблицы RTF → нативные Table |
| **doc** (biff/OLE2) | `cfb` (чтение OLE-контейнера) + собственный экстрактор текст-потока Word Binary Format | самый сложный формат: таблицы — по пиксельным табуляциям и cell-mark (0x07); при `--allow-external` опционально делегирование внешнему конвертеру |

Все декодеры **не строят полный DOM документа в памяти** — только текущий
элемент/чанк. Для HTML-гигантов используется streaming-парсер `lol_html`-стиля
(переписывание на лету) или собственный SAX-обход.

---

## 7. Автоопределение структуры (`oryamd-detect`)

Работает поверх IR: у блоков, помеченных `SourceKind::Raw`, определяется тип.
Эвристики включаются флагом `--detect` (по умолчанию включён) и настраиваются
в `oryamd.toml`.

### 7.1 Таблицы

Табличность ищется на двух уровнях:

**а) Табличный текст (plain text из txt/pdf/doc):**

1. **Разделители** — `|`, `\t`, `;`, `;`-подобные колонки: строка = строка таблицы,
   если консистентное число разделителей ≥ 2 в ≥ 3 соседних строках.
2. **Колонки по выравниванию** — для PDF/DOC с координатами глифов: слова
   кластеризуются по X-координатам (допуск = медианный межколоночный зазор);
   ≥ 3 строк с одинаковой сеткой → таблица.
3. **Табличные данные без разделителей** — регулярность паттерна
   (`число, число, число` / `дата, число`), повторяющийся ритм токенов.
4. **Шапка** — первая строка считается заголовком, если она текстовая, а
   последующие содержат числа/даты в тех же колонках; иначе таблица без шапки.
5. **Проверка знака** — между таблицами обязателен абзац-разделитель (пустая
   строка или строка без разделителей); короткие «псевдотаблицы» (1 строка)
   остаются абзацами.

**б) Таблицы из разметки источника** (docx `w:tbl`, odt, html `<table>`, RTF)
берутся нативно и детектор не трогает.

### 7.2 Списки

1. Маркеры: `•`, `—`, `-`, `*`, `▪`, `·` в начале строки → маркированный список.
2. Нумерация: `1.`, `1)`, `а)`, `I.`, `§` и их локализованные варианты → упорядоченный.
3. Уровень вложенности — по величине отступа (нормировка на медианный шаг отступа,
   устойчиво к табам/пробелам).
4. Склейка: строки без маркера продолжают предыдущий пункт, если абзац не начат
   с заголовочной эвристики.
5. Checklist: `[ ]`, `[x]` → task-лист.

### 7.3 Заголовки

1. Нативные: стили Word/ODT (Heading 1–6), HTML h1–h6, шрифтовые размеры PDF.
2. Эвристика: строка короче 120 символов, без точки в конце, за которой следует
   пустая строка и/или подчёркивание (`===`, `---`), нумерация вида
   «1.», «1.2.», «Глава N» → заголовок соответствующего уровня.

### 7.4 Использование нативной структуры в приоритете

Декодер помечает блоки нативными типами (стили, теги). Анализатор применяется
**только** к `Raw`-блокам. Флаги: `--detect=auto|force|off`,
`--table-sensitivity=low|normal|high` — управляют порогами детектора.

---

## 8. Рендерер Markdown

* Профили: **GFM** (по умолчанию, таблицы `| --- |`), **CommonMark** (таблицы
  деградируют в code-block, если профиль строгий), **GitHub** (task-lists, footnotes).
* Экранирование спецсимволов (`*`, `_`, `|`, `#`, `<`, `>`) — только там, где нужно.
* Потоковая запись: рендерер потребляет `Iterator<Item = Block>` и пишет в
  `BufWriter` — выходной файл пишется параллельно с парсингом входного.
* Опции: `--wrap=never|width:N`, `--heading-offset=N`, `--frontmatter` (метаданные
  файла: имя, размер, дата, источник), `--image-mode=link|skip|extract`.

---

## 9. API библиотеки и FFI

Ядро — чистый Rust crate `oryamd-core` (cargo-пакет). Поверх него:

### 9.1 C-ABI (`oryamd-ffi`)

```c
// liboryamd.so / .dll / .dylib
int  oryamd_version(char* buf, size_t len);
int  oryamd_convert_file(const char* in, const char* out, const char* opts_json);
int  oryamd_convert_stream(FILE* in, FILE* out, const char* opts_json,
                           void (*progress)(double pct, void* user), void* user);
const char* oryamd_last_error(void);
```

Ошибка — код возврата + thread-local сообщение; паники Rust перехватываются
(`std::panic::catch_unwind`) и превращаются в коды ошибок — граница FFI никогда
не разворачивает стек наружу.

### 9.2 Java / Maven / Gradle (`oryamd-jni` + `bindings/java`)

* `jni` crate; jar содержит класс `ai.oryamd.OryaMD` с `native`-методами и
  нативные библиотеки для win-x64, linux-x64/aarch64, macos-x64/aarch64,
  загружаются через `NativeLoader` во временный каталог (`System.load`).
* Публикация: **Maven Central** (groupId `ai.oryamd`, классификаторы
  `windows-x86_64`, `linux-x86_64`, `macos-x86_64`, `macos-aarch64`).
  Для Gradle — тот же артефакт: `implementation("ai.oryamd:oryamd:1.x")`.
* Стриминговый API: `OryaMD.convert(Path in, Path out, Options)` +
  `Iterator<Block>`-подобный `DocumentReader` для по-блочной обработки гигантов.

### 9.3 Python / pip (`oryamd-py`)

* `PyO3` + `maturin`; пакет `oryamd` на PyPI с wheels для всех платформ.
* API: `oryamd.convert_file(in, out, **opts)`, `oryamd.convert_bytes(data, fmt)` → `str`,
  `oryamd.iter_blocks(path)` — генератор для потоковой обработки.
* Для очень больших файлов — `convert_file` пишет на диск через Rust-стриминг,
  не через Python-строки (без копирования в Python-кучу).

### 9.4 Node / npm (`oryamd-napi`)

* `napi-rs`; пакет `oryamd` на npm c `optionalDependencies`-платформами
  (`@oryamd/win32-x64`, `@oryamd/linux-x64-gnu`, `@oryamd/darwin-arm64`, ...).
* API: `convertFile(in, out, opts)`, `convertBuffer(buf, opts)`,
  async-версии на libuv threadpool; `AsyncTask` для больших файлов.

### 9.5 Cargo

```toml
[dependencies]
oryamd-core = "1"
# или «всё в одном» с декодерами:
oryamd = { version = "1", features = ["pdf", "office", "html"] }
```

Feature-флаги позволяют собрать лёгкое ядро без тяжёлых парсеров.

---

## 10. CLI (`oryamd-cli`)

```
oryamd convert <input>... [-o out.md] [--format auto|docx|pdf|...]
oryamd convert ./dir --recursive --out-dir md/ --parallel 8
oryamd detect <input>          # показать распознанную структуру (для отладки эвристик)
oryamd formats                 # список поддерживаемых форматов
```

Флаги: `--threads`, `--detect`, `--profile gfm|commonmark`, `--table-sensitivity`,
`--frontmatter`, `--config oryamd.toml`, `--allow-external` (внешние инструменты
для экзотики). Коды выхода: 0 ок, 1 ошибка формата, 2 I/O, 3 частичный успех (batch).

---

## 11. Дистрибуция и упаковка

| Целевая платформа | Артефакт | Инструмент |
|-------------------|----------|-----------|
| Windows CLI | `oryamd-x86_64-pc-windows-msvc.zip` (+exe) | `cargo-dist` |
| Windows установщик | `oryamd-setup.msi` | **WiX Toolset** (реестр, PATH, ярлыки, upgrade-код) |
| Linux | `oryamd-linux-x86_64.tar.gz`, **AppImage**, `.deb`, `.rpm` | cargo-dist + appimage-packaging + cargo-deb / cargo-generate-rpm |
| macOS | `oryamd-macos-universal2.tar.gz` (x86_64+aarch64), `.pkg`/`.dmg` | lipo / cargo-dist + pkgbuild |
| Docker | `oryamd:1` — multi-stage, финальный слой `gcr.io/distroless/cc` (~15 МиБ) | Dockerfile в `packaging/docker` |
| Java | `ai.oryamd:oryamd` на Maven Central | maven-publish workflow (jar + нативные классификаторы) |
| Python | `oryamd` wheels на PyPI | `maturin build --ci` (maturin-action) |
| Node | `oryamd` + `@oryamd/*-платформы` на npm | napi-rs CLI (prebuilt binaries) |
| Rust | crates.io: `oryamd-core`, `oryamd` | `cargo publish` |

### Release-конвейер (GitHub Actions)

```
tag v1.x.x
  ├── cargo-dist:   сборка CLI для win/linux/mac + msi + appimage + deb/rpm + docker push
  ├── napi-rs:      сборка нативных либ → npm publish (платформенные пакеты)
  ├── maturin:      wheels для py3.9–3.13 (win/mac/linux, x64+arm64) → PyPI
  ├── JNI:          cargo build --release (jni feature) → jar + классификаторы → Maven Central
  └── crates.io:    cargo publish
```

Все сборки воспроизводимы: pinned toolchains (`rust-toolchain.toml`), lock-файлы,
_SBOM_ (cargo-auditable), подпись артефактов (cosign/minisign), checksums.

---

## 12. Производительность

* **Профилирование:** `cargo flamegraph`, ` criterion`-бенчмарки на корпусе
  файлов (по одному на формат, 1 КиБ → 1 ГиБ синтетические гиганты).
* **Целевые метрики** (на 1 ядре, текстовый поток):
  * txt/csv: ≥ 100 МиБ/с;
  * html/xml: ≥ 30 МиБ/с;
  * docx/odt/epub (распаковка ZIP): ≥ 20 МиБ/с;
  * pdf: ≥ 10 МиБ/с (лимит — сложность извлечения текста);
  * память: ≤ 64 МиБ сверх буферов независимо от размера файла.
* **Приёмы:** нулевые копирования (`Cow<str>`, `bytes::Bytes`), пулы строк
  (`string_cache`) для повторяющихся стилей, `SmallVec` для спанов,
  pre-sized буферы, SIMD-поиск разделителей (`memchr`) в txt/csv.
* **Регресс-защита:** benchmark-джоба в CI с порогами — падение > 10 % ломает сборку.

---

## 13. Надёжность и обработка ошибок

* Ошибки — `thiserror`-типы: `FormatError`, `IoError`, `ConfigError`, `Unsupported`.
  Декодер никогда не паникует; битые блоки → `Block::Paragraph` c пометкой + warning
  в лог (`tracing`), а не падение всего конверта (`--strict` включает падение).
* Логирование: `tracing` + `tracing-subscriber`, уровни через `ORYAMD_LOG`.
* Тестирование:
  * unit — эвристики детектора на фиксированных корпусах (golden-файлы вход/выход);
  * интеграционные — матрица «формат × размер × кодировка × платформа»;
  * fuzzing — `cargo-fuzz` на декодерах (zip/xml/pdf — первоочередные);
  * property-тесты — конвертация не теряет ни одного непробельного символа
    (для форматов без потерь), идемпотентность `detect`.
* Кроссплатформенность: CI-джобы win/msvc, linux/gnu+musl, macos universal2.

---

## 14. Безопасность

* Парсинг недоверенных файлов: парсеры без `unsafe`-кода где возможно;
  лимиты распаковки ZIP (zip-bomb protection: max compression ratio, max entries);
  лимиты глубины XML/HTML вложенности; таймаут и лимит памяти на документ
  (`--max-mem`, `--timeout`).
* FFI-граница: никакие указатели из чужого кода не разыменовываются без проверки
  длины; буферы только через предоставленные `len`.
* Docker: distroless, non-root пользователь, read-only rootfs.

---

## 15. Дорожная карта

| Фаза | Содержание |
|------|-----------|
| **M0 — ядро** | IR, конвейер, стриминг, рендерер GFM; txt + csv + html |
| **M1 — офис** | docx, xlsx, odt, epub (нативные структуры + эвристики) |
| **M2 — сложные** | pdf (постранично + координатный детектор таблиц), rtf, xls, doc |
| **M3 — дистрибуция** | exe/msi/AppImage/deb/rpm/pkg, Docker, cargo-dist release |
| **M4 — биндинги** | C-ABI → PyO3 (pip), napi-rs (npm), JNI (maven/gradle), crates.io |
| **M5 — твик качества** | калибровка эвристик на корпусах, benchmarks, fuzzing, v1.0 |

---

## 16. Принятые упрощения и риски

* **doc (Word 97-2003)** — проприетарный формат; собственный экстрактор покрывает
  текст, списки и простые таблицы; сложное форматирование может теряться.
  Опция `--allow-external` позволяет делегировать внешнему конвертеру.
* **PDF-таблицы** — в PDF нет табличной модели, детектор работает по координатам
  глифов и работает хуже на «рваных» таблицах; `--table-sensitivity` и
  ручная разметка через `--table-range` — обходные пути.
* Сканированные PDF (растровые) требуют OCR — вне скоупа v1 (флаг `--ocr` —
  точка расширения).
