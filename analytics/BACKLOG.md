# OryaMD — Backlog

> Операционная детализация [ROADMAP.md](ROADMAP.md) поверх [ARCHITECT.md](ARCHITECT.md).
> Каждый эпик привязан к стадии дорожной карты, каждая задача — к разделу спека
> и (где применимо) к ADR. Задача попадает в стадию только через DoD стадии.

---

## Легенда

| Поле | Значения |
|---|---|
| Приоритет | **P0** — стадия не закрывается без задачи; **P1** — важно; **P2** — нужно; **P3** — nice to have |
| Размер | **S** ≤ 1 день; **M** ≤ 3 дня; **L** ≤ 1 неделя; **XL** > 1 недели |
| Статус | `backlog` → `in-progress` → `done` (помечается в таблице) |
| Ссылки | раздел ARCHITECT.md, ADR, DoD стадии |

Правила: (1) у каждой задачи — критерий приёмки в колонке «Детали»; (2) задача
считается готовой, когда её приёмка покрыта тестами/метриками корпуса;
(3) P0-задачи эпика не перемешиваются с задачами других стадий.

---

## Сводка по эпикам

| Эпик | Стадия | Тема | Приоритет |
|---|---|---|---|
| [E1](#e1--ядро-конвейера-mvp) | MVP | IR, стриминг, рендерер | P0 |
| [E2](#e2--декодеры-простых-форматов-mvp) | MVP | txt, csv, html | P0 |
| [E3](#e3--эвристики-v0-mvp) | MVP | заголовки, списки, таблицы | P0 |
| [E4](#e4--cli-и-петля-качества-mvp) | MVP | CLI, golden-корпус, property-тесты | P0 |
| [E5](#e5--docprofile-alpha) | ALPHA | контекстный профиль документа | P0 |
| [E6](#e6--детектор-v2-и-confidence-merge-alpha) | ALPHA | каскад эвристик, confidence-merge, --explain | P0 |
| [E7](#e7--zip-xml-движок-и-office-декодеры-alpha) | ALPHA | движок zip-xml → docx, xlsx, пресеты | P0 |
| [E8](#e8--широта-форматов-beta) | BETA | pdf, odt, epub, json/xml-маппинг, batch, безопасность, логи | P0 |
| [E9](#e9--v10-рабочий-инструмент-prod) | PROD | rtf, xls, doc, FFI-биндинги, упаковка, fuzzing | P0/P1 |
| [E10](#e10--экосистема-и-доверие-extended-prod) | EXTENDED-PROD | Maven, SBOM, подписи, калибровка | P1 |
| [E11](#e11--расширение-скоупа-future) | FUTURE | OCR, WASM, URL, плагины | P2 |
| [E12](#e12--стратегические-направления-extended-future) | EXTENDED-FUTURE | RAG-слой, ML, сервер, diff, DSL | P3 (RFC) |
| [E13](#e13--gui-mvp-tauri-simple-alpha) | ALPHA (после E7-4) | UI-MVP: Tauri Simple-режим, установщики CLI + GUI | P0 |
| [E14](#e14--gui-alpha-прогресс-отмена-бейджи-beta) | BETA | UI-ALPHA: EventBridge, прогресс, отмена, бейджи, DocProfile-tuning | P0/P1 |
| [E15](#e15--gui-beta-advanced-панель-prod) | PROD | UI-BETA: Advanced-панель, маппинг UI ↔ CLI, «показать команду» | P1 |
| [E16](#e16--gui-prod-отчёт-история-локализация-extended-prod) | EXTENDED-PROD | UI-PROD: отчёт `--explain`, история, RU/EN | P1/P2 |

---

## E1 — Ядро конвейера (MVP)

> Цель: сквозной конвейер «декодер → IR → рендерер» со стримингом и
> детерминированным параллелизмом. Источник: ARCHITECT.md §2–5, §9;
> [ADR-0001](adr/ADR-0001-unified-ir-pipeline.md), [ADR-0002](adr/ADR-0002-streaming-backpressure.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E1-1 | Workspace-структура crates | структура раздела 3: `oryamd-core`, `oryamd-decoders`, `oryamd-tabular`, `oryamd-detect`, `oryamd-cli` | S | P0 |
| E1-2 | Модель IR | `Block`/`Span`/`ListItem`/`Align`, `SourceKind`, sidecar-annotations, `Block::Unknown {raw, hint}`; golden-тест на все варианты enum | M | P0 |
| E1-3 | Стриминговый IR | `Iterator<Item = Block>`, `TableChunk {table_id, header, rows}`; рендерер начинает писать до конца парсинга | M | P0 |
| E1-4 | Reader-слой | `ByteSource` (File/mmap, BufReader, Cursor); bounded-каналы crossbeam, backpressure; буферы 1–8 МиБ | L | P0 |
| E1-5 | GFM-рендерер | таблицы `\| --- \|`, экранирование `*_\|#<>`, `\|` в ячейках → `\\|`; потоковая запись в BufWriter | M | P0 |
| E1-6 | Многопоточность | rayon-воркеры, порядок через indexed-итераторы/пересборку по индексу чанка; `--threads N`; вывод детерминирован | M | P0 |
| E1-7 | Формат-детектор | magic bytes + расширение + сниффер содержимого; таблица декодеров | S | P0 |

---

## E2 — Декодеры простых форматов (MVP)

> Цель: три формата MVP при O(блока) памяти. Источник: ARCHITECT.md §5.2, §6.

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E2-1 | Декодер txt | `encoding_rs` + `chardetng`, чтение по строкам, группировка в абзацы, буфер абзацев фиксированного размера | M | P0 |
| E2-2 | Декодер csv | `csv` crate: настоящий streaming reader, sniffing разделителя/кавычек, первая строка → header | S | P0 |
| E2-3 | Декодер html | `html5ever`/`scraper`, дерево чанками; h1–h6, table, ul/ol, pre/code; `--selector` | L | P0 |

---

## E3 — Эвристики v0 (MVP)

> Цель: базовая структура для форматов без нативной разметки.
> Источник: ARCHITECT.md §7.1–7.3; [ADR-0005](adr/ADR-0005-heuristic-escalation.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E3-1 | Заголовки | короткая строка + пустая строка / подчёркивание `===`, `---`; нумерация «1.», «1.2.», «Глава N» | M | P0 |
| E3-2 | Списки | маркеры `• — - * ▪ ·`; нумерация `1.`, `1)`, `а)`, `I.`; вложенность по отступу (нормировка на медианный шаг); checklist `[ ]`/`[x]` | M | P0 |
| E3-3 | Таблицы (tier 0/1) | ритм разделителей `\|`, `\t`, `;` через memchr; ≥ 3 соседних строк с консистентными колонками; шапка по «текст сверху / числа снизу»; псевдотаблицы из 1 строки остаются абзацами | M | P0 |

---

## E4 — CLI и петля качества (MVP)

> Цель: качество измеряется корпусом с первого дня.
> Источник: ARCHITECT.md §11, §14; DoD MVP в [ROADMAP.md](ROADMAP.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E4-1 | CLI `convert` | `oryamd convert <input>... [-o out.md]`; коды выхода 0/1/2/3; `--threads`; `--format` | M | P0 |
| E4-2 | Golden-корпус v0 | ≥ 20 файлов на формат (txt/csv/html), golden in/out; матрица «формат × размер × кодировка» | M | P0 |
| E4-3 | Property-тест потери символов | конвертация не теряет ни одного непробельного символа; идемпотентность detect; детерминизм колонок | M | P0 |
| E4-4 | CI | сборка win/msvc, linux/gnu+musl, macos universal2; corpus-джоба с метриками в PR | M | P0 |
| E4-5 | `oryamd formats` | список поддерживаемых форматов CLI | S | P2 |

---

## E5 — DocProfile (ALPHA)

> Цель: глобальные эвристики при O(константа) памяти.
> Источник: ARCHITECT.md §4.1, §18.1; [ADR-0004](adr/ADR-0004-doc-profile.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E5-1 | Структура DocProfile | `DelimiterRhythm`, `IndentProfile`, `XCluster`, `SizeHistogram`, `MarkerSet`, `Encoding`, `WidthProfile` | L | P0 |
| E5-2 | Первый стриминг-проход | mmap: дешёвый второй проход; pipe/stdin: online-достраивание профиля | M | P0 |
| E5-3 | Кэш профиля | `oryamd profile in.docx -o doc.dat`; переиспользование в CI-калибровке | S | P2 |

---

## E6 — Детектор v2 и confidence-merge (ALPHA)

> Цель: эвристики перестают быть «чёрным ящиком».
> Источник: ARCHITECT.md §5.5, §7.5, §18.3–18.4; [ADR-0005](adr/ADR-0005-heuristic-escalation.md), [ADR-0006](adr/ADR-0006-confidence-merge.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E6-1 | Каскад эскалации | tier 0 (memchr-фильтры) → tier 1 (статистики DocProfile) → tier 2 (тяжёлые); ранний выход при confidence ≥ порога | L | P0 |
| E6-2 | Кластеризация X-координат | слова кластеризуются по X (допуск = медианный зазор); только для выживших кандидатов; готово к pdf в BETA | L | P1 |
| E6-3 | Confidence-merge | `StructureDecision {kind, source, confidence, evidence}`; нативное побеждает при confidence ≥ 0.5; вырожденное нативное понижает confidence; конфликт — по высшему confidence | L | P0 |
| E6-4 | `oryamd detect --explain` | дерево решений: правило, статистики, пороги; машинно-читаемый вывод для калибровки | M | P0 |
| E6-5 | Флаги детектора | `--detect=auto\|force\|off`, `--table-sensitivity=low\|normal\|high` | S | P1 |
| E6-6 | Склейка перенесённых строк | строки без маркера продолжают предыдущий пункт; склейка на границе чанков логируется на DEBUG | M | P1 |

---

## E7 — zip-xml движок и Office-декодеры (ALPHA)

> Цель: 4 формата по цене одного движка.
> Источник: ARCHITECT.md §6.1, §18.2; [ADR-0003](adr/ADR-0003-decoder-families-engines.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E7-1 | Движок zip-xml | потоковое чтение ZIP-записей (`read_zipfile_from_stream`), quick-xml event-режим, резолв `_rels`, маппинг стилей/нумерации; без построения DOM | XL | P0 |
| E7-2 | Декодер docx | pStyle → Heading, нумерация → списки, `w:tbl` → Table; конфигурация движка + тонкий слой специфики | L | P0 |
| E7-3 | Декодер xlsx | `calamine` ленивые листы; лист → GFM-таблица; объединённые ячейки → дублирование значения + sidecar-аннотация | M | P0 |
| E7-4 | Пресеты | `--preset report\|spreadsheet\|api\|book` — готовые связки флагов; «нулевой флаг даёт хороший результат» | S | P1 |
| E7-5 | CI-гейт golden docx/xlsx | изменение вывода на docx/xlsx-корпусе ломает сборку | S | P0 |
| E7-6 | zip-bomb protection | лимиты compression ratio и числа записей | M | P0 |

---

## E8 — Широта форматов (BETA)

> Цель: все 13 форматов + табличный json/xml + batch + безопасность + логи.
> Источник: ARCHITECT.md §6, §8, §14–16; [ADR-0007](adr/ADR-0007-json-xml-tabular-mapping.md), [ADR-0009](adr/ADR-0009-event-logging.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E8-1 | Декодер pdf | постраничный парсер (`pdf-extract`/собственный), координаты слов, страница утилизируется; таблицы только через эвристику | XL | P0 |
| E8-2 | Декодеры odt, epub | «строка конфигурации» поверх zip-xml: styles.xml → заголовки, `table:table`, spine OPF → главы | M | P0 |
| E8-3 | Табличный маппер json | правила §8.1: массив записей → таблица, скаляры → 1 колонка, объект → key-value, вложенность → стратегии §8.3 | L | P0 |
| E8-4 | Табличный маппер xml | правила §8.2: sibling-элементы → строки, атрибуты → `@`-колонки, `#text`, namespaces `--xml-ns=keep\|strip`, смешанный контент | L | P0 |
| E8-5 | Стриминг json/xml | `StreamDeserializer` по элементу, чанки строк `TableChunk`, `--stream-strict` (вторичный проход по ключу-группировке) | L | P0 |
| E8-6 | Флаги табличного маппера | `--json-mode=table\|list\|raw`, `--nested`, `--flatten-depth`, `--xml-mixed`, `--table-name`, `--heterogeneity-threshold`, `--max-columns` | M | P0 |
| E8-7 | Batch-режим | `convert ./dir --recursive --out-dir --parallel 8`; распределение по воркерам; код выхода 3 при частичном успехе | M | P0 |
| E8-8 | Восстановление после ошибок | битый блок → Paragraph + warning; `--strict`; `--json-on-error=skip\|fail`; счётчик ошибок в сводке | M | P0 |
| E8-9 | Лимиты безопасности | zip-bomb, глубина XML/HTML, billion-laughs (без DTD-раскрытия), `--max-mem`, `--timeout` | M | P0 |
| E8-10 | Событийное логирование | tracing, событийная модель §16.2, инвариант ERROR §16.3, агрегация повторов, `--trace-range`, ротация `--log-file`, `pipeline_stall`, чанковые спаны §16.5 | L | P0 |
| E8-11 | Декодер doc (прототип) | `cfb` + экстрактор Word Binary Format; таблицы по cell-mark (0x07); полнота гарантируется только в PROD (E9-3) | L | P2 |

---

## E9 — v1.0, рабочий инструмент (PROD)

> Цель: долгий хвост форматов, биндинги, полная упаковка, цели производительности.
> Источник: ARCHITECT.md §6, §10, §12–13; [ADR-0008](adr/ADR-0008-ffi-bindings.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E9-1 | Декодер rtf | токенизатор (rtf-parser-подобный); группы → стили; RTF-таблицы → нативные Table | M | P0 |
| E9-2 | Декодер xls | `calamine` (biff) | S | P0 |
| E9-3 | Декодер doc (полный) | текст, списки, простые таблицы; сложное форматирование может теряться; `--allow-external` | XL | P0 |
| E9-4 | C-ABI `oryamd-ffi` | `oryamd_convert_file/stream`, `progress`-callback; паники → `catch_unwind` → коды ошибок; `oryamd_last_error` | L | P0 |
| E9-5 | Python-биндинг | PyO3 + maturin; `convert_file`, `convert_bytes`, `iter_blocks`; wheels py3.9–3.13 (win/mac/linux, x64+arm64) | L | P1 |
| E9-6 | Node-биндинг | napi-rs; `convertFile`, `convertBuffer`, async на threadpool; `optionalDependencies`-платформы | L | P1 |
| E9-7 | cargo-dist | zip/tar.gz для win/linux/mac; включаемые джобы msi/appimage/deb/rpm/pkg | L | P1 |
| E9-8 | MSI + Docker | WiX (PATH, ярлыки, upgrade-код); distroless, non-root, read-only rootfs | M | P1 |
| E9-9 | Fuzzing | cargo-fuzz: json, zip, xml, pdf; 24 ч без crash | M | P0 |
| E9-10 | Бенчмарки | criterion на корпусе (1 КиБ → 1 ГиБ); гейт: деградация > 10 % ломает сборку | M | P0 |
| E9-11 | Оптимизации | `Cow<str>`, string_cache, SmallVec, SIMD memchr — только по профилю | M | P2 |

---

## E10 — Экосистема и доверие (EXTENDED-PROD)

> Источник: ARCHITECT.md §10.2, §12; [ADR-0010](adr/ADR-0010-staged-release.md).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E10-1 | JNI + Maven Central | jar + нативные классификаторы (win/linux/macos × x64/arm64), `NativeLoader` во временный каталог; `ai.oryamd:oryamd` | L | P1 |
| E10-2 | SBOM и checksums | cargo-auditable; checksums для всех артефактов | S | P1 |
| E10-3 | Подписи и воспроизводимость | cosign/minisign; pinned toolchains, lock-файлы, воспроизводимые сборки | M | P1 |
| E10-4 | Рендер-опции | `--frontmatter`, `--image-mode=link\|skip\|extract`, профили commonmark/github | M | P1 |
| E10-5 | `--table-range` | ручная разметка таблиц для сложных PDF | S | P2 |
| E10-6 | Публичная калибровка | калибровка эвристик на публичном корпусе; публикация метрик корпуса | M | P1 |

---

## E11 — Расширение скоупа (FUTURE)

> Правило: каждая фича — за feature-флагом, ядро не тяжелеет.
> Источник: ARCHITECT.md §20–21.

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E11-1 | OCR сканированных PDF | `--ocr` — точка расширения из §20 | XL | P2 |
| E11-2 | WASM-сборка | браузер/edge; ядро без OS-зависимостей | L | P2 |
| E11-3 | Источники URL/HttpStream | `ByteSource::HttpStream`; декодеры работают с сетью как с файлом | M | P2 |
| E11-4 | Сноски и комментарии docx | извлечение в sidecar-аннотации | M | P2 |
| E11-5 | Multi-sheet xlsx | связанные документы вместо одного файла | M | P2 |
| E11-6 | Декодеры-плагины | динамическая загрузка декодеров | L | P3 |

---

## E12 — Стратегические направления (EXTENDED-FUTURE)

> Правило: отдельный RFC на каждое направление; в ядро — только с метриками.

| ID | Задача | Детали | Приоритет |
|---|---|---|---|
| E12-1 | RAG-слой | `--chunk-by-heading`: чанкинг по заголовкам с метаданными для RAG/LLM | P3 (RFC) |
| E12-2 | ML-детектор таблиц | обучение на golden-корпусе; каскад §5.5 остаётся fast-path | P3 (RFC) |
| E12-3 | Серверный режим | REST/gRPC | P3 (RFC) |
| E12-4 | `oryamd diff` | дифф двух конвертаций | P3 (RFC) |
| E12-5 | DSL community-декодеров | декларативное описание декодера | P3 (RFC) |
| E12-6 | Коннекторы S3/GDrive | источники данных | P3 (RFC) |
| E12-7 | md → docx | обратная конвертация | P3 (RFC) |

---

## E13 — GUI MVP: Tauri Simple (ALPHA, после E7-4)

> Цель: запускаемая версия продукта с визуальным интерфейсом — установщики
> содержат CLI + GUI ([ADR-0011](adr/ADR-0011-core-gui-split.md)).
> Источник: [UI-ARCHITECT.md](UI-ARCHITECT.md) §1–5, §7;
> [UI-PROMPTS.md](UI-PROMPTS.md) §2–3. Стартует сразу после E7-4 (пресеты),
> до закрытия ALPHA-DoD.

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E13-1 | Tauri-каркас, `QueueModel`, правило результата | `crates/oryamd-ui/` (`src-tauri/{main,commands,session,queue,options}.rs` + TS-фронт); `enqueue`/`convert` без отмены; `.md` рядом с исходниками; UI не содержит логики декодирования — промпт UI-MVP-1 | L | P0 |
| E13-2 | Auto-пресеты по формату | `auto_options(path)` → `detect_format` → `Preset::options()` из core (единый источник истины); без `DocProfile`; `manual > auto` — промпт UI-MVP-2 | M | P0 |
| E13-3 | SimpleView | dropzone (drag&drop + клик-альтернатива), очередь, статусы `Converting/Done/Failed/Skipped`, базовая сводка, WCAG AA, таблица строк-ключей — промпт UI-MVP-3 | M | P0 |
| E13-4 | Установщики CLI + GUI | tauri-bundler в cargo-dist: msi/AppImage/deb/rpm/pkg/dmg включают CLI exe + GUI; Docker — только CLI; бандл той же стадии в GitHub Releases | M | P0 |

**Приёмка эпика:** сценарий «перетащил файлы → Конвертировать → `.md` рядом →
сводка» работает на win/linux/macos; `cargo test -p oryamd-ui` зелёный;
UI-слой не содержит логики декодирования.

---

## E14 — GUI ALPHA: прогресс, отмена, бейджи (BETA)

> Цель: живой отклик UI на стриминговый конвейер без изменения ядра.
> Источник: [UI-ARCHITECT.md](UI-ARCHITECT.md) §4.3, §7.1, §8;
> [UI-PROMPTS.md](UI-PROMPTS.md) §4. Зависимости: streaming-события core
> (E8-10, ADR-0009), `DocProfile` (E5).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E14-1 | EventBridge и прогресс per-file | подписка на события стадий конвейера (`Progress {pct, stage}`); mmap → позиция/размер, zip → счётчик записей; без прогресса — неопределённый индикатор | L | P0 |
| E14-2 | Отмена | по файлу и по партии; обрыв на границе чанка; частичный вывод удаляется (инвариант: нет «наполовину конвертированных») | M | P0 |
| E14-3 | Warning-бейджи | агрегат `Block::Unknown` + низкий confidence → бейдж «N элементов преобразованы приблизительно» с раскрытием | M | P1 |
| E14-4 | Auto-tuning по `DocProfile` | уточнения §5.2 UI-ARCHITECT поверх пресета; логируются; кнопка «перекрыть» | M | P1 |

---

## E15 — GUI BETA: Advanced-панель (PROD)

> Цель: полный контроль без потери «Simple-first» — продвинутый режим как
> «видимая CLI-командная строка». Источник: [UI-ARCHITECT.md](UI-ARCHITECT.md) §6,
> §6.3; [UI-PROMPTS.md](UI-PROMPTS.md) §5. Зависимости: стабильные флаги CLI
> (E6–E9).

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E15-1 | Advanced-панель | все контролы §6.1, зависимости контролов; финальная валидация — `ConvertOptions::validate()` ядра | L | P1 |
| E15-2 | Тест-таблица маппинга | «контрол UI ↔ флаг CLI ↔ опция core» гоняется в CI; расхождение ломает сборку; новый флаг CLI без маппинга = красная сборка | M | P1 |
| E15-3 | «Показать команду» | рендер эквивалентной CLI-строки из `ConvertOptions` | S | P1 |
| E15-4 | SettingsStore | персистентность в `settings.toml`; режим `simple|advanced` запоминается | S | P2 |

---

## E16 — GUI PROD: отчёт, история, локализация (EXTENDED-PROD)

> Источник: [UI-ARCHITECT.md](UI-ARCHITECT.md) §8, §10; [UI-PROMPTS.md](UI-PROMPTS.md) §5.

| ID | Задача | Детали / приёмка | Размер | Приоритет |
|---|---|---|---|---|
| E16-1 | Отчёт `--explain` per-file | трассировка детектора в UI: нативное/угаданное/улики; отчёт не блокирует результат | M | P1 |
| E16-2 | История конвертаций | локальный журнал (вход, выход, статусы, время); открытие результата | M | P2 |
| E16-3 | Локализация RU/EN | все строки через таблицу ключей; тексты ошибок — через `UiError`-маппинг | M | P2 |

---

## Зависимости

```
E1 (ядро) ──► E2 (декодеры MVP) ──► E3 (эвристики v0) ──► E4 (CLI + корпус)
   │                                                              │
   └────────────► E5 (DocProfile) ──► E6 (детектор v2 + confidence)
                                           │
E7 (zip-xml → docx/xlsx, пресеты) ◄───────┘
   │
   ├──► E13 (GUI MVP: Tauri Simple + установщики CLI + GUI)   [ALPHA, после E7-4]
   │
   └──► E8 (pdf/odt/epub + json/xml + batch + безопасность + логи)
            │
            ├──► E14 (GUI ALPHA: EventBridge, отмена, бейджи)  [BETA, после E8-10]
            │
            └──► E9 (rtf/xls/doc + FFI + упаковка + fuzzing)
                     │
                     ├──► E15 (GUI BETA: Advanced-панель)       [PROD]
                     │
                     └──► E10 (Maven + SBOM + подписи + калибровка)
                              │
                              └──► E16 (GUI PROD: отчёт, история, RU/EN) [EXTENDED-PROD]
                                       │
                                       └──► E11 → E12 (по спросу и RFC)
```

UI-эпики E13–E16 — параллельный трек над тем же ядром: `oryamd-ui` потребляет
`oryamd-core` напрямую по Rust API ([ADR-0011](adr/ADR-0011-core-gui-split.md)),
без изменений ядра. Подробные промпты задач — [UI-PROMPTS.md](UI-PROMPTS.md).
