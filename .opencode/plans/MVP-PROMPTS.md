# MVP-PROMPTS.md

> Промпты для генерации кода MVP фазы OryaMD  
> Основано на: [ARCHITECT.md](/analytics/ARCHITECT.md), [ROADMAP.md](/analytics/ROADMAP.md), [BACKLOG.md](/analytics/BACKLOG.md), ADR

---

## 1. Введение и цели MVP

**Цель MVP:** Доказать работающий сквозной конвейер на простых форматах с измеримыми метриками качества.

**DoD (Definition of Done):**
- Память на 1 ГиБ txt/csv ≤ 64 МиБ сверх буферов
- Потерянные непробельные символы = 0 (property-тест)
- Полнота таблиц на txt/csv-корпусе ≥ 70%
- Детерминизм вывода (двукратный прогон совпадает побайтово)

**Эпики MVP:** E1 (ядро), E2 (декодеры), E3 (эвристики), E4 (CLI+качество)

**Ключевые ADR:** ADR-0001, ADR-0002, ADR-0003, ADR-0005 (tier 0/1)

---

## 2. Промпты для ядра конвейера (E1)

### 2.1 IR (Intermediate Representation) - ADR-0001

**Системный промпт:**
```
Создай enum Block и Span для промежуточного представления документов согласно ADR-0001.

Требования:
1. Block должен содержать все типы контента: Heading, Paragraph, Table, List, CodeBlock, Quote, Rule, Image, Unknown
2. Unknown { raw: String, hint: Option<String> } - обязательный для сохранения всех символов
3. Span: Text, Bold, Italic, Code, Link { href, spans }
4. ListItem: depth, task: Option<bool>, blocks
5. Align: None, Left, Center, Right
6. SourceKind: Native, Detected
7. Sidecar-annotations через HashMap<String, Value> в каждом блоке
8. Property-тест: конвертация не теряет ни одного непробельного символа

Реализуй:
- Структуру с нулевыми копиями где возможно
- Итератор<Item = Block> для стриминга
- TableChunk для больших таблиц
```

**Тестовый сценарий:**
```rust
#[test]
fn test_no_character_loss() {
    let input = "Простой текст с таблицей\n| col1 | col2 |\n|------|------|\n| val1 | val2 |";
    let blocks = convert_to_ir(input);
    let output = render_to_markdown(&blocks);
    assert_eq!(input.replace(" ", ""), output.replace(" ", ""));
}
```

### 2.2 Стриминг и backpressure - ADR-0002

**Системный промпт:**
```
Создай систему стриминга с backpressure согласно ADR-0002.

Требования:
1. ByteSource enum: File(mmap), BufReader, Cursor, HttpStream
2. Bounded-каналы crossbeam-channel между стадиями
3. backpressure: медленная стадия тормозит предыдущую
4. rayon-воркеры для независимых единиц (страницы, листы, элементы)
5. Детерминизм вывода через indexed-итераторы
6. Writer однопоточный, BufWriter
7. --threads N и --threads 1 режимы

Реализуй:
- Стадии: decode -> detect -> render -> write
- Память O(блока), а не O(файла)
-Overlap стадий: рендер начинает писать до конца парсинга
```

**Тестовый сценарий:**
```rust
#[test]
fn test_large_file_memory_usage() {
    let large_file = create_1gb_test_file();
    let memory_before = measure_memory();
    
    convert_file(&large_file, "output.md");
    
    let memory_after = measure_memory();
    let memory_delta = memory_after - memory_before;
    
    assert!(memory_delta < 64 * 1024 * 1024); // < 64MB
}
```

### 2.3 Многопоточность с детерминизмом

**Системный промпт:**
```
Реализуй многопоточную обработку с сохранением порядка.

Требования:
1. rayon для параллельной обработки независимых блоков
2. Страницы PDF, листы XLSX, элементы JSON - параллельно
3. Порядок вывода детерминирован через пересборку по индексу
4. --threads N (по умолчанию num_cpus)
5. --threads 1 полностью однопоточный режим

Реализуй:
- rayon::indexed_iterators для сохранения порядка
- Batch-обработку для множества файлов
- Thread-safe каналы между воркерами
```

---

## 3. Промпты для декодеров форматов (E2)

### 3.1 Декодер TXT

**Системный промпт:**
```
Создай декодер для TXT формата.

Требования:
1. encoding_rs + chardetng для детекции кодировки
2. Чтение по строкам с BufReader
3. Группировка строк в абзацы
4. Буфер абзацев фиксированного размера
5. SourceKind::Raw для всех блоков
6. Стриминг: Iterator<Item = Block>

Реализуй:
- Поддержку UTF-8, UTF-16, Windows-1251
- Авто-детекцию кодировки
- Группировку по пустым строкам
- Лимиты на размер абзаца
```

**Тестовый сценарий:**
```rust
#[test]
fn test_txt_decoding() {
    let test_data = b"Hello, world!\n\nThis is second paragraph.\nWith \t tab.";
    let blocks = txt_decoder().decode(test_data);
    
    assert_eq!(blocks.len(), 2);
    assert!(matches!(blocks[0], Block::Paragraph { .. }));
    assert!(matches!(blocks[1], Block::Paragraph { .. }));
}
```

### 3.2 Декодер CSV

**Системный промпт:**
```
Создай декодер для CSV формата.

Требования:
1. csv crate: настоящий streaming reader
2. Авто-детекция разделителя (,, \t, ;)
3. Детекция кавычек (" ', `)
4. Первая строка -> header таблицы
5. SourceKind::Native для таблиц
6. Стриминг: строки по одной

Реализуй:
- sniffing разделителя по первым 10 строкам
- Обработку escaped кавычек
- Пустые ячейки -> пустые строки
- Лимиты на количество колонок
```

**Тестовый сценарий:**
```rust
#[test]
fn test_csv_detection() {
    let csv_data = "name,age,city\nJohn,25,NYC\nJane,30,LA";
    let blocks = csv_decoder().decode(csv_data.as_bytes());
    
    assert!(matches!(blocks[0], Block::Table { .. }));
    if let Block::Table { header, rows, .. } = &blocks[0] {
        assert_eq!(header.len(), 3);
        assert_eq!(rows.len(), 2);
    }
}
```

### 3.3 Декодер HTML

**Системный промпт:**
```
Создай декодер для HTML формата.

Требования:
1. html5ever/scraper для парсинга
2. Дерево строится чанками
3. Поддержка: h1-h6, table, ul/ol, pre/code
4. --selector для фильтрации контента
5. SourceKind::Native для семантических элементов
6. Стриминг: итератор по блокам

Реализуй:
- Обработку больших HTML без DOM
- Сохранение атрибутов в аннотациях
- Нормализацию относительных ссылок
- Обработку mixed content
```

**Тестовый сценарий:**
```rust
#[test]
fn test_html_semantic_elements() {
    let html = "<h1>Title</h1><p>Paragraph</p><table><tr><td>Cell</td></tr></table>";
    let blocks = html_decoder().decode(html.as_bytes());
    
    assert!(matches!(blocks[0], Block::Heading { .. }));
    assert!(matches!(blocks[1], Block::Paragraph { .. }));
    assert!(matches!(blocks[2], Block::Table { .. }));
}
```

---

## 4. Промпты для эвристик v0 (E3)

### 4.1 Детектор заголовков

**Системный промпт:**
```
Создай детектор заголовков для tier 0/1 эвристик.

Требования:
1. Короткая строка (< 120 символов) + пустая строка -> заголовок
2. Подчёркивание: ===, --- после строки -> заголовок уровня
3. Нумерация: "1.", "1.2.", "Глава N" -> заголовок
4. SourceKind::Detected для распознанных заголовков
5. Confidence на основе длины и контекста

Реализуй:
- tier 0: фильтр по длине и наличию точки
- tier 1: статистика по соседним строкам
- Ранний выход при confidence >= 0.8
```

**Тестовый сценарий:**
```rust
#[test]
fn test_heading_detection() {
    let lines = vec![
        "Introduction".to_string(),
        "".to_string(),
        "This is content".to_string(),
        "1. Section 1".to_string(),
        "=== Section 2 ===".to_string(),
    ];
    
    let detections = detect_headings(&lines);
    assert_eq!(detections.len(), 3);
    assert!(detections[0].confidence > 0.8);
}
```

### 4.2 Детектор списков

**Системный промпт:**
```
Создай детектор списков для tier 0/1 эвристик.

Требования:
1. Маркеры: •, —, -, *, ▪, · в начале строки -> маркированный список
2. Нумерация: 1., 1), а), I. -> упорядоченный список
3. Уровень вложенности по отступу (нормировка на медианный шаг)
4. Checklist: [ ], [x] -> task-лист
5. SourceKind::Detected
6. Склейка строк без маркера с предыдущим пунктом

Реализуй:
- tier 0: memchr поиск маркеров в начале строки
- tier 1: статистика по консистентности отступов
- Нормализацию табов/пробелов
```

**Тестовый сценарий:**
```rust
#[test]
fn test_list_detection() {
    let lines = vec![
        "• Item 1".to_string(),
        "• Item 2".to_string(),
        "  • Nested".to_string(),
        "1. Numbered".to_string(),
    ];
    
    let detections = detect_lists(&lines);
    assert_eq!(detections.len(), 2); // 2 списка + вложенный
    assert!(detections[0].ordered == false);
    assert!(detections[1].ordered == true);
}
```

### 4.3 Детектор таблиц (tier 0/1)

**Системный промпт:**
```
Создай детектор таблиц для tier 0/1 эвристик.

Требования:
1. Разделители: |, \t, ; через memchr поиск
2. ≥ 3 соседних строк с консистентным числом колонок -> таблица
3. Шапка: текст сверху / числа снизу -> header
4. Псевдотаблицы (1 строка) остаются абзацами
5. SourceKind::Detected
6. Confidence на основе консистентности

Реализуй:
- tier 0: memchr фильтр строк без разделителей
- tier 1: статистика по консистентности колонок
- Ранний выход при confidence >= 0.7
- Обработку mixed content в ячейках
```

**Тестовый сценарий:**
```rust
#[test]
fn test_table_detection() {
    let lines = vec![
        "| Name | Age | City |".to_string(),
        "|------|-----|------|".to_string(),
        "| John | 25  | NYC  |".to_string(),
        "| Jane | 30  | LA   |".to_string(),
    ];
    
    let detections = detect_tables(&lines);
    assert_eq!(detections.len(), 1);
    assert!(detections[0].confidence > 0.7);
    assert_eq!(detections[0].rows.len(), 2);
}
```

---

## 5. Промпты для CLI и петли качества (E4)

### 5.1 CLI convert

**Системный промпт:**
```
Создай CLI интерфейс для oryamd convert.

Требования:
1. Команда: oryamd convert <input>... [-o out.md]
2. Коды выхода: 0 (ок), 1 (ошибка формата), 2 (I/O), 3 (частичный успех)
3. Флаги: --threads N, --format auto|txt|csv|html
4. Обработка множества входных файлов
5. Прогресс-бар для больших файлов

Реализуй:
- Аргумент parsing с clap
- Валидацию входных файлов
- Обработку ошибок с выводом в stderr
- Логирование с tracing
```

**Тестовый сценарий:**
```bash
# Тест CLI
oryamd convert input.txt -o output.md
echo $?  # должен вернуть 0

oryamd convert nonexistent.txt
echo $?  # должен вернуть 1

oryamd convert file1.txt file2.csv -o output/
echo $?  # должен вернуть 0 или 3
```

### 5.2 Golden-корпус

**Системный промпт:**
```
Создай систему golden-корпуса для тестирования.

Требования:
1. ≥ 20 тестовых файлов на каждый формат (txt, csv, html)
2. Golden input/output пары
3. Матрица тестов: формат × размер × кодировка
4. CI интеграция с проверкой изменений

Реализуй:
- Структуру тестовых данных
- Сравнение побайтовое для детерминизма
- Отчет о регрессиях в выводе
- Пропуск тестов при отсутствии данных
```

**Тестовый сценарий:**
```rust
#[test]
fn test_golden_corpus() {
    for test_case in golden_corpus::iter() {
        let output = convert(&test_case.input);
        assert_eq!(output, test_case.expected, "Golden test failed: {}", test_case.name);
    }
}
```

### 5.3 Property-тест потерь символов

**Системный промпт:**
```
Создай property-тест для проверки отсутствия потерь символов.

Требования:
1. Конвертация не теряет ни одного непробельного символа
2. Идемпотентность детектора
3. Детерминизм порядка колонок и таблиц
4. Тесты для всех форматов MVP

Реализуй:
- Сравнение входа и выхода без пробелов
- Генерацию случайных документов
- Проверку sidecar-аннотаций
- Тесты для граничных случаев
```

**Тестовый сценарий:**
```rust
#[test]
fn test_no_character_loss() {
    let test_strings = vec![
        "Простой текст",
        "Текст с таблицей\n| a | b |\n|---|---|\n| 1 | 2 |",
        "Список:\n• пункт 1\n• пункт 2",
        "Код\n```rust\nlet x = 1;\n```",
    ];
    
    for input in test_strings {
        let output = convert_to_markdown(input);
        let input_clean = input.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let output_clean = output.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        assert_eq!(input_clean, output_clean);
    }
}
```

---

## 6. Промпты для ALPHA компонентов (частично в MVP)

### 6.1 DocProfile - ADR-0004

**Системный промпт:**
```
Создай DocProfile для глобальных эвристик.

Требования:
1. DelimiterRhythm: ритм |, \t, ; и консистентность
2. IndentProfile: медианный шаг отступов
3. XCluster: кластеры X-координат глифов
4. SizeHistogram: гистограмма шрифтов
5. Память O(константа)
6. Кэширование и переиспользование

Реализуй:
- Первый стриминг-проход для сбора статистик
- Онлайн-достраивание для pipe/stdin
- Кэш в файл для повторных конвертаций
```

### 6.2 Confidence-merge - ADR-0006

**Системный промпт:**
```
Создай систему confidence-merge для слияния структур.

Требования:
1. StructureDecision { kind, source, confidence, evidence }
2. Нативная структура побеждает при confidence >= 0.5
3. Вырожденная нативная структура понижает confidence
4. Конфликт решается по высшему confidence
5. --explain для вывода дерева решений

Реализуй:
- Машинно-читаемый evidence
- Калибровку порогов корпусом
- Трейсинг решений для отладки
```

---

## 7. Тестовые сценарии MVP

### 7.1 Метрики производительности

```rust
#[test]
fn test_performance_metrics() {
    let large_file = create_1gb_test_file();
    
    // Память
    let memory_before = measure_memory();
    convert_file(&large_file, "output.md");
    let memory_after = measure_memory();
    assert!(memory_after - memory_before < 64 * 1024 * 1024);
    
    // Скорость
    let start = Instant::now();
    convert_file(&large_file, "output.md");
    let duration = start.elapsed();
    let throughput = (1024 * 1024 * 1024) as f64 / duration.as_secs_f64();
    assert!(throughput > 100_000_000.0); // > 100 MB/s for txt/csv
}
```

### 7.2 Тесты на детерминизм

```rust
#[test]
fn test_determinism() {
    let test_inputs = vec![
        "simple text",
        "table data\n| a | b |\n|---|---|",
        "list\n• item1\n• item2",
    ];
    
    for input in test_inputs {
        let output1 = convert_to_markdown(input);
        let output2 = convert_to_markdown(input);
        assert_eq!(output1, output2, "Output is not deterministic");
    }
}
```

### 7.3 Тесты на полноту таблиц

```rust
#[test]
fn test_table_completeness() {
    let test_cases = vec![
        ("simple table", 0.9),  // 90% полнота ожидается
        ("complex table", 0.7), // 70% полнота ожидается
        ("pseudo table", 0.0),  // не таблица
    ];
    
    for (input, expected_completeness) in test_cases {
        let blocks = convert_to_ir(input);
        let table_completeness = calculate_table_completeness(&blocks);
        assert!(table_completeness >= expected_completeness);
    }
}
```

---

## 8. Критерии приемки MVP

### 8.1 Технические критерии

- [ ] **Память**: ≤ 64 МиБ сверх буферов на 1 ГиБ файла
- [ ] **Потеря символов**: 0 непробельных символов потеряно
- [ ] **Полнота таблиц**: ≥ 70% на txt/csv-корпусе
- [ ] **Детерминизм**: вывод идентичен при повторном прогоне
- [ ] **Стриминг**: работает с файлами любого размера
- [ ] **Многопоточность**: --threads N работает корректно
- [ ] **Обработка ошибок**: graceful fallback с предупреждениями

### 8.2 Функциональные критерии

- [ ] **Форматы**: txt, csv, html конвертируются без падений
- [ ] **Заголовки**: детектируются с confidence > 0.8
- [ ] **Списки**: детектируются с nested поддержкой
- [ ] **Таблицы**: детектируются по разделителям
- [ ] **CLI**: oryamd convert работает с кодами выхода 0/1/2/3
- [ ] **Golden-корпус**: все тесты проходят
- [ ] **Property-тесты**: все тесты проходят

### 8.3 Качество кода

- [ ] **Тесты coverage**: > 80% для модулей ядра
- [ ] **Линтеры**: все проверки pass
- [ ] **Документация**: публичные API документированы
- [ ] **Безопасность**: нет unsafe кода где возможно
- [ ] **Память**: нет утечек памяти

---

## 9. Промпты для UI компонента (UI-MVP)

### 9.1 Tauri приложение - Simple режим

**Системный промпт:**
```
Создай Tauri приложение для Simple режима UI согласно UI-ARCHITECT.md.

Требования:
1. Dropzone для drag&drop файлов и папок
2. Очередь файлов с прогрессом (QueueModel)
3. Auto-режим: автоматический выбор пресета на DocProfile
4. Правило результата: файлы сохраняются рядом с исходниками
5. Минималистичный интерфейс без настроек
6. EventBridge для прогресса и предупреждений из ядра

Реализуй:
- oryamd-ui/src-tauri/commands.rs: enqueue, convert, cancel
- oryamd-ui/src-tauri/events.rs: Progress, Warning, Done, Failed
- oryamd-ui/src-tauri/session.rs: QueueModel, SettingsStore
- oryamd-ui/src/views/simple.ts: dropzone, очередь, прогресс
```

**Тестовый сценарий:**
```rust
#[test]
fn test_simple_mode_auto_detection() {
    let session = Session::new();
    let files = vec!["report.docx", "data.csv", "notes.txt"];
    
    for file in files {
        session.enqueue(file);
    }
    
    let options = session.build_auto_options();
    assert!(matches!(options.preset, Some(Preset::Report)));
    assert_eq!(options.threads, num_cpus::get());
}
```

### 9.2 Auto-режим и DocProfile интеграция

**Системный промпт:**
```
Создай auto-режим для UI согласно UI-ARCHITECT.md §5.

Требования:
1. Алгоритм auto_options(): detect_format + DocProfile.scan + preset selection
2. Поверх пресета: auto-уточнения по DocProfile
3. Manual > auto: пользовательские настройки перекрывают auto
4. Логирование auto-решений для advanced-режима
5. Интеграция с DocProfile ядра (O(константа) памяти)

Реализуй:
- oryamd-ui/src-tauri/auto.rs: auto_options() функция
- Правила для PDF, JSON, CSV, TXT, XLSX
- Маппинг DocProfile сигналов → CLI флаги
- Тесты на auto-детерминизм
```

**Тестовый сценарий:**
```rust
#[test]
fn test_auto_spreadsheet_detection() {
    let doc_profile = DocProfile {
        delimiter: DelimiterRhythm { consistent: true, primary: ';' },
        // ... другие поля
    };
    
    let options = auto_options("data.csv", &doc_profile);
    assert_eq!(options.preset, Some(Preset::Spreadsheet));
    assert_eq!(options.table_sensitivity, TableSensitivity::High);
}
```

### 9.3 EventBridge и прогресс

**Системный промпт:**
```
Создай EventBridge для событий конвейера в UI.

Требования:
1. UiEvent enum: Progress, Warning, Done, Failed
2. Маппинг ошибок ядра на пользовательские тексты
3. ProgressEvent с stage: Detecting|Decoding|Heuristics|Rendering
4. WarningEvent из tracing-лога конвейера
5. Реальное время без блокировки конвейера

Реализуй:
- Подписку на bounded-каналы ядра
- Преобразование событий в UI-события
- Отображение прогресса для стриминговых форматов
- Агрегацию предупреждений в бейджи
```

**Тестовый сценарий:**
```rust
#[test]
fn test_event_bridge_mapping() {
    let core_event = CoreEvent::Progress {
        job: JobId(1),
        pct: Some(0.62),
        stage: Stage::Heuristics,
    };
    
    let ui_event = EventBridge::map(core_event);
    assert!(matches!(ui_event, UiEvent::Progress { job, pct, stage }
        if job == JobId(1) && pct == Some(0.62) && stage == Stage::Heuristics));
}
```

### 9.4 QueueModel и управление очередью

**Системный промпт:**
```
Создай QueueModel для управления файлами в очереди.

Требования:
1. QueueItem: input, output, status, stats
2. ItemStatus: Waiting|Detecting|Converting(pct)|Done|Failed|Skipped
3. FileStats: время, размер, счётчик предупреждений, Unknown-блоки
4. Обработка дубликатов и неподдерживаемых форматов
5. Отмена по файлу и по всей партии

Реализуй:
- Статус на основе событий EventBridge
- Правило вычисления output пути
- Обработку ошибок конвертации
- Историю конвертаций
```

**Тестовый сценарий:**
```rust
#[test]
fn test_queue_output_rule() {
    let queue = QueueModel::new();
    queue.enqueue("report.docx");
    
    let item = queue.get_item(0).unwrap();
    assert_eq!(item.output, PathBuf::from("report.md"));
    
    queue.enqueue("archive/data/");
    let dir_item = queue.get_item(1).unwrap();
    assert_eq!(dir_item.output, PathBuf::from("archive/data/data.md"));
}
```

---

## 10. Критерии приемки UI-MVP

### 10.1 Simple режим критерии

- [ ] **Dropzone**: принимает drag&drop файлов и папок
- [ ] **Auto-детекция**: автоматически выбирает пресет по типу файла
- [ ] **Очередь**: показывает прогресс и статус каждого файла
- [ ] **Правило результата**: файлы сохраняются рядом с исходниками
- [ ] **Предупреждения**: свёрнутые бейджи с расшифровкой
- [ ] **Отмена**: работает для текущего файла и всей партии

### 10.2 Auto-режим критерии

- [ ] **DocProfile интеграция**: использует O(константа) памяти
- [ ] **Presets**: report, spreadsheet, api, book auto-выбор
- [ ] **Auto-уточнения**: CSV-разделитель, PDF-сканы, JSON-таблицы
- [ ] **Manual > auto**: пользовательские настройки сохраняются
- [ ] **Логирование**: показывает auto-решения в advanced

### 10.3 Интеграция с ядром критерии

- [ ] **EventBridge**: события конвейера в реальном времени
- [ ] **Error mapping**: понятные пользовательские сообщения об ошибках
- [ ] **OptionsBuilder**: маппинг UI-контролов → CLI флаги
- [ ] **Progress streaming**: для больших файлов
- [ ] **Memory limits**: ≤ 64MB сверх буферов

---

**Примечание:** Промпты должны использоваться для генерации кода с учетом спецификаций Rust и лучших практик. Каждый компонент должен быть покрыт тестами и соответствовать DoD MVP фазы. UI-MVP должен следовать принципу "Simple-first" из UI-ARCHITECT.md.