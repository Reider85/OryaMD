//! Golden corpus and table completeness metric tests.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use oryamd_core::{
    run_pipeline, AnnotationValue, Annotations, BlockKind, ByteSource, ConvertOptions, DecodeCfg,
    DecodeError, DetectCfg, DetectMode, Format, IrEvent, OutputTarget, PipelineHooks, Span,
    TableChunk, TableChunkValidator, Unsupported, ANNOTATION_HAS_HEADER, BUFFER_DEFAULT_BYTES,
};
use oryamd_decoders::DecoderRegistry;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Manifest {
    #[serde(default)]
    case: Vec<ManifestCase>,
}

#[derive(Clone, Debug, Deserialize)]
struct ManifestCase {
    id: String,
    format: String,
    encoding: String,
    size_class: String,
    #[serde(default)]
    categories: Vec<String>,
    /// Whether this case must have a `.expected.tables.json` sidecar.
    #[serde(default)]
    expect_tables: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
struct ExpectedTables {
    #[serde(default)]
    tables: Vec<ExpectedTable>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
struct ExpectedTable {
    #[serde(default)]
    header: Vec<String>,
    #[serde(default)]
    rows: Vec<Vec<String>>,
}

fn corpus_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("corpus")
}

fn load_manifest() -> Manifest {
    let path = corpus_root().join("manifest.toml");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
    toml::from_str(&text)
        .unwrap_or_else(|error| panic!("failed to parse {}: {error}", path.display()))
}

fn extension_for(format: &str) -> &str {
    match format {
        "txt" => "txt",
        "csv" => "csv",
        "html" => "html",
        other => panic!("unknown corpus format {other}"),
    }
}

fn case_paths(case: &ManifestCase) -> (PathBuf, PathBuf, PathBuf) {
    let dir = corpus_root().join(&case.format);
    let ext = extension_for(&case.format);
    (
        dir.join(format!("{}.{ext}", case.id)),
        dir.join(format!("{}.golden.md", case.id)),
        dir.join(format!("{}.expected.tables.json", case.id)),
    )
}

fn bless_enabled_from_env(bless: Option<&OsStr>, ci: Option<&OsStr>) -> bool {
    let blessed = bless.is_some_and(|value| !value.is_empty());
    if blessed && ci.is_some() {
        panic!("BLESS_GOLDEN must not be set in CI");
    }
    blessed
}

fn bless_enabled() -> bool {
    bless_enabled_from_env(
        std::env::var_os("BLESS_GOLDEN").as_deref(),
        std::env::var_os("CI").as_deref(),
    )
}

fn pipeline_hooks(registry: &Arc<DecoderRegistry>) -> PipelineHooks {
    let format_registry = Arc::clone(registry);
    let decoder_registry = Arc::clone(registry);
    PipelineHooks::new(
        Box::new(move |head, path| {
            oryamd_decoders::detect_format(format_registry.as_slice(), path, head)
        }),
        Box::new(move |src, file_format, cfg| {
            let id = oryamd_decoders::format_id(file_format);
            let decoder = decoder_registry.get(id).ok_or_else(|| {
                DecodeError::Unsupported(Unsupported::Format(format!("no decoder for '{id}'")))
            })?;
            decoder.decode(src, cfg)
        }),
        Box::new(oryamd_detect::analyze),
    )
}

fn convert_in_process(input: &Path, selector: Option<&str>) -> Vec<u8> {
    let options = ConvertOptions {
        format: Format::Auto,
        threads: 1,
        detect: DetectMode::Auto,
        html_selector: selector.map(str::to_owned),
        output: OutputTarget::Stdout,
        ..Default::default()
    };
    let source = ByteSource::from_path(input, BUFFER_DEFAULT_BYTES)
        .unwrap_or_else(|error| panic!("failed to open {}: {error}", input.display()));
    let decode_cfg = DecodeCfg {
        html_selector: selector.map(str::to_owned),
        ..DecodeCfg::default()
    };
    let detect_cfg = DetectCfg::default();
    let registry = Arc::new(DecoderRegistry::new());
    let mut out = Vec::new();
    run_pipeline(
        source,
        Some(input),
        &options,
        &decode_cfg,
        &detect_cfg,
        pipeline_hooks(&registry),
        &mut out,
    )
    .unwrap_or_else(|error| panic!("conversion failed for {}: {error}", input.display()));
    out
}

fn write_golden(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|error| panic!("failed to create {}: {error}", parent.display()));
    }
    fs::write(path, bytes)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
}

fn unified_diff(expected: &[u8], actual: &[u8]) -> String {
    let old = String::from_utf8_lossy(expected);
    let new = String::from_utf8_lossy(actual);
    similar::TextDiff::from_lines(old.as_ref(), new.as_ref())
        .unified_diff()
        .header("golden", "actual")
        .to_string()
}

fn check_output(case_name: &str, output: Vec<u8>) -> Vec<u8> {
    assert!(
        !output.contains(&b'\r'),
        "case {case_name} produced CR bytes in output"
    );
    output
}

fn assert_golden_present(case_name: &str, golden: &Path, bless: bool) {
    assert!(
        golden.is_file() || bless,
        "missing golden for case {case_name}: {} (golden mismatch must fail, not skip)",
        golden.display()
    );
}

fn assert_golden_matches(case_name: &str, expected: &[u8], actual: &[u8]) {
    if actual != expected {
        panic!(
            "golden mismatch for case {case_name}\n{}",
            unified_diff(expected, actual)
        );
    }
}

#[test]
fn golden_cases_match_byte_for_byte() {
    let manifest = load_manifest();
    assert!(!manifest.case.is_empty(), "manifest has no cases");
    let bless = bless_enabled();

    for case in &manifest.case {
        let (input, golden, _) = case_paths(case);
        assert!(
            input.is_file(),
            "missing corpus input for case {}: {}",
            case.id,
            input.display()
        );
        assert_golden_present(&case.id, &golden, bless);

        let actual = check_output(&case.id, convert_in_process(&input, None));

        if bless {
            write_golden(&golden, &actual);
        } else {
            let expected = fs::read(&golden).unwrap_or_else(|error| {
                panic!("failed to read golden {}: {error}", golden.display())
            });
            assert_golden_matches(&case.id, &expected, &actual);
        }
    }
}

#[test]
fn html_selector_case_matches() {
    let bless = bless_enabled();
    let cases = [
        (
            "html_13_selector",
            ".content",
            "html_13_selector.selector.golden.md",
        ),
        (
            "html_26_void_selector.pick",
            ".pick",
            "html_26_void_selector.pick.golden.md",
        ),
        (
            "html_26_void_selector.rule",
            "#rule",
            "html_26_void_selector.rule.golden.md",
        ),
    ];
    for (case_id, selector, golden_name) in cases {
        let input_name = match case_id {
            "html_13_selector" => "html_13_selector.html",
            _ => "html_26_void_selector.html",
        };
        let input = corpus_root().join("html").join(input_name);
        let golden = corpus_root().join("html").join(golden_name);
        assert!(
            input.is_file(),
            "missing selector input: {}",
            input.display()
        );
        assert_golden_present(case_id, &golden, bless);

        let actual = check_output(case_id, convert_in_process(&input, Some(selector)));

        if bless {
            write_golden(&golden, &actual);
        } else {
            let expected = fs::read(&golden)
                .unwrap_or_else(|error| panic!("failed to read {}: {error}", golden.display()));
            assert_golden_matches(case_id, &expected, &actual);
            let markdown = String::from_utf8(actual).expect("selector output is utf8");
            if case_id.starts_with("html_26_void_selector") {
                assert!(
                    !markdown.contains("should not be selected")
                        && !markdown.contains("also not selected"),
                    "selector {selector} swallowed following paragraphs: {markdown:?}"
                );
            }
        }
    }
}

fn check_tree_sizes(dir: &Path) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("failed to read dir {}: {error}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|error| panic!("failed to read entry: {error}"));
        let path = entry.path();
        let metadata = entry
            .metadata()
            .unwrap_or_else(|error| panic!("failed to stat {}: {error}", path.display()));
        if metadata.is_dir() {
            check_tree_sizes(&path);
        } else {
            assert!(
                metadata.len() <= 1024 * 1024,
                "corpus file {} exceeds 1 MiB",
                path.display()
            );
        }
    }
}

fn check_sidecar(sidecar: &Path) {
    let text = fs::read_to_string(sidecar)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", sidecar.display()));
    let parsed: ExpectedTables = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("failed to parse {}: {error}", sidecar.display()));
    assert!(
        !parsed.tables.is_empty(),
        "sidecar {} has no tables",
        sidecar.display()
    );
}

#[test]
fn corpus_shape_is_valid() {
    let manifest = load_manifest();
    let bless = bless_enabled();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut categories_by_format: BTreeMap<&str, BTreeMap<String, ()>> = BTreeMap::new();
    let mut encodings_by_format: BTreeMap<&str, BTreeMap<String, ()>> = BTreeMap::new();

    for case in &manifest.case {
        *counts.entry(case.format.as_str()).or_insert(0) += 1;
        assert!(
            matches!(case.format.as_str(), "txt" | "csv" | "html"),
            "case {} has unknown format {}",
            case.id,
            case.format
        );
        assert!(
            matches!(case.size_class.as_str(), "small" | "medium"),
            "case {} has unknown size_class {}",
            case.id,
            case.size_class
        );
        assert!(
            matches!(
                case.encoding.as_str(),
                "utf8" | "utf8_bom" | "utf16le_bom" | "utf16be_bom" | "windows1251"
            ),
            "case {} has unknown encoding {}",
            case.id,
            case.encoding
        );
        assert!(
            !case.categories.is_empty(),
            "case {} has no categories",
            case.id
        );
        let categories = categories_by_format
            .entry(case.format.as_str())
            .or_default();
        for category in &case.categories {
            categories.insert(category.clone(), ());
        }
        encodings_by_format
            .entry(case.format.as_str())
            .or_default()
            .insert(case.encoding.clone(), ());

        let (input, golden, sidecar) = case_paths(case);
        assert!(
            input.is_file(),
            "missing input for case {}: {}",
            case.id,
            input.display()
        );
        assert_golden_present(&case.id, &golden, bless);
        if case.expect_tables {
            assert!(
                sidecar.is_file(),
                "case {} expects tables but has no sidecar: {}",
                case.id,
                sidecar.display()
            );
            check_sidecar(&sidecar);
        } else if sidecar.is_file() {
            check_sidecar(&sidecar);
        }
    }

    for format in ["txt", "csv", "html"] {
        let count = counts.get(format).copied().unwrap_or(0);
        assert!(count >= 20, "format {format} has only {count} cases");
    }

    let required_categories: [(&str, &[&str]); 3] = [
        (
            "txt",
            &[
                "heading",
                "underlined",
                "numbered",
                "list",
                "bullet",
                "nested",
                "checkboxes",
                "table",
                "separator",
                "pseudo_table",
                "multiple",
                "malformed",
                "crlf",
                "bom",
                "encoding",
                "cyrillic",
                "empty",
                "whitespace",
                "long_lines",
            ],
        ),
        (
            "csv",
            &[
                "comma",
                "semicolon",
                "tsv",
                "quotes",
                "ragged",
                "crlf",
                "bom",
                "encoding",
                "cyrillic",
                "empty",
                "long_lines",
                "malformed",
            ],
        ),
        (
            "html",
            &[
                "headings",
                "paragraphs",
                "inline",
                "links",
                "images",
                "list",
                "nested",
                "table",
                "code",
                "selector",
                "entities",
                "malformed",
                "crlf",
                "bom",
                "encoding",
                "cyrillic",
                "empty",
                "mixed",
            ],
        ),
    ];
    for (format, required) in required_categories {
        for category in required {
            assert!(
                categories_by_format
                    .get(format)
                    .is_some_and(|present| present.contains_key(*category)),
                "format {format} is missing required category {category}"
            );
        }
    }

    let required_encodings: [(&str, &[&str]); 3] = [
        (
            "txt",
            &[
                "utf8",
                "utf8_bom",
                "utf16le_bom",
                "utf16be_bom",
                "windows1251",
            ],
        ),
        (
            "csv",
            &[
                "utf8",
                "utf8_bom",
                "utf16le_bom",
                "utf16be_bom",
                "windows1251",
            ],
        ),
        ("html", &["utf8", "utf8_bom", "windows1251"]),
    ];
    for (format, required) in required_encodings {
        for encoding in required {
            assert!(
                encodings_by_format
                    .get(format)
                    .is_some_and(|present| present.contains_key(*encoding)),
                "format {format} is missing required encoding {encoding}"
            );
        }
    }

    check_tree_sizes(&corpus_root());
}

fn normalize_cell(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out
}

fn table_cells(table: &ExpectedTable) -> Vec<String> {
    let mut cells = Vec::new();
    for cell in &table.header {
        cells.push(normalize_cell(cell));
    }
    for row in &table.rows {
        for cell in row {
            cells.push(normalize_cell(cell));
        }
    }
    cells
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CaseScore {
    expected_cells: usize,
    matched_cells: usize,
    extra_cells: usize,
    extra_rows: usize,
    extra_tables: usize,
}

impl CaseScore {
    fn completeness(&self) -> f64 {
        if self.expected_cells == 0 {
            1.0
        } else {
            self.matched_cells as f64 / self.expected_cells as f64
        }
    }
}

fn score_tables(expected: &[ExpectedTable], actual: &[ExpectedTable]) -> CaseScore {
    let mut score = CaseScore::default();
    for (index, expected_table) in expected.iter().enumerate() {
        let expected_cells = table_cells(expected_table);
        score.expected_cells += expected_cells.len();
        let Some(actual_table) = actual.get(index) else {
            continue;
        };
        let actual_cells = table_cells(actual_table);
        for (expected_cell, actual_cell) in expected_cells.iter().zip(actual_cells.iter()) {
            if expected_cell == actual_cell {
                score.matched_cells += 1;
            }
        }
        score.extra_cells += actual_cells.len().saturating_sub(expected_cells.len());
        score.extra_rows += actual_table
            .rows
            .len()
            .saturating_sub(expected_table.rows.len());
    }
    score.extra_tables = actual.len().saturating_sub(expected.len());
    score
}

fn table(header: &[&str], rows: &[&[&str]]) -> ExpectedTable {
    ExpectedTable {
        header: header.iter().map(|cell| (*cell).to_owned()).collect(),
        rows: rows
            .iter()
            .map(|row| row.iter().map(|cell| (*cell).to_owned()).collect())
            .collect(),
    }
}

#[test]
fn completeness_metric_counts_only_expected_cells() {
    let expected = vec![table(&["a", "b"], &[&["1", "2"], &["3", "4"]])];
    let actual = vec![table(
        &[" a ", "b"],
        &[&["1", "x"], &["3", "4"], &["extra", "row"]],
    )];
    let score = score_tables(&expected, &actual);
    assert_eq!(score.expected_cells, 6);
    assert_eq!(score.matched_cells, 5);
    assert_eq!(score.extra_rows, 1);
    assert_eq!(score.extra_cells, 2);
    assert_eq!(score.extra_tables, 0);
    assert!((score.completeness() - 5.0 / 6.0).abs() < 1e-9);

    let collapsed = score_tables(
        &[table(&["hello   world"], &[])],
        &[table(&["  hello\t world  "], &[])],
    );
    assert_eq!(collapsed.expected_cells, 1);
    assert_eq!(collapsed.matched_cells, 1);

    let missing_table = score_tables(&expected, &[]);
    assert_eq!(missing_table.expected_cells, 6);
    assert_eq!(missing_table.matched_cells, 0);

    let extra_table = score_tables(
        &[table(&["a"], &[])],
        &[table(&["a"], &[]), table(&["b"], &[])],
    );
    assert_eq!(extra_table.extra_tables, 1);
    assert_eq!(extra_table.completeness(), 1.0);
}

fn span_text(span: &Span, out: &mut String) {
    match span {
        Span::Text(text) | Span::Code(text) => out.push_str(text),
        Span::Bold(spans) | Span::Italic(spans) => {
            for nested in spans {
                span_text(nested, out);
            }
        }
        Span::Link { spans, .. } => {
            for nested in spans {
                span_text(nested, out);
            }
        }
    }
}

fn spans_cells(spans: &[Span]) -> Vec<String> {
    spans
        .iter()
        .map(|span| {
            let mut text = String::new();
            span_text(span, &mut text);
            text
        })
        .collect()
}

fn actual_table(header: &[Span], rows: &[Vec<Span>], annotations: &Annotations) -> ExpectedTable {
    let header_cells = spans_cells(header);
    let has_header = !header_cells.is_empty()
        && !matches!(
            annotations.get(ANNOTATION_HAS_HEADER),
            Some(AnnotationValue::Bool(false))
        );
    let mut table = ExpectedTable::default();
    if has_header {
        table.header = header_cells;
    } else if !header_cells.is_empty() {
        table.rows.push(header_cells);
    }
    table.rows.extend(rows.iter().map(|row| spans_cells(row)));
    table
}

fn collect_event(tables: &Mutex<Vec<ExpectedTable>>, event: &IrEvent) {
    let mut guard = tables.lock().expect("table sink lock");
    match event {
        IrEvent::Block(block) => {
            if let BlockKind::Table { header, rows, .. } = &block.kind {
                guard.push(actual_table(header, rows, &block.annotations));
            }
        }
        IrEvent::TableChunk(chunk) => {
            if chunk.is_first {
                let mut table = actual_table(&chunk.header, &[], &chunk.annotations);
                table
                    .rows
                    .extend(chunk.rows.iter().map(|row| spans_cells(row)));
                guard.push(table);
            } else if let Some(last) = guard.last_mut() {
                last.rows
                    .extend(chunk.rows.iter().map(|row| spans_cells(row)));
            }
        }
    }
}

fn collect_tables(input: &Path, format: &str) -> Vec<ExpectedTable> {
    let tables = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&tables);
    let options = ConvertOptions {
        format: match format {
            "csv" => Format::Csv,
            "txt" => Format::Txt,
            other => panic!("unsupported metric format {other}"),
        },
        threads: 1,
        detect: DetectMode::Auto,
        html_selector: None,
        output: OutputTarget::Stdout,
        ..Default::default()
    };
    let source = ByteSource::from_path(input, BUFFER_DEFAULT_BYTES)
        .unwrap_or_else(|error| panic!("failed to open {}: {error}", input.display()));
    let decode_cfg = DecodeCfg::default();
    let detect_cfg = DetectCfg::default();
    let registry = Arc::new(DecoderRegistry::new());
    let hooks = pipeline_hooks(&registry).with_work(Box::new(move |event: IrEvent| {
        collect_event(&sink, &event);
        event
    }));
    let mut out = Vec::new();
    run_pipeline(
        source,
        Some(input),
        &options,
        &decode_cfg,
        &detect_cfg,
        hooks,
        &mut out,
    )
    .unwrap_or_else(|error| panic!("pipeline failed for {}: {error}", input.display()));
    let guard = tables.lock().expect("table sink lock");
    guard.clone()
}

#[test]
fn table_completeness_meets_threshold() {
    let manifest = load_manifest();
    let mut rows: Vec<(String, CaseScore)> = Vec::new();
    let mut total = CaseScore::default();

    for case in &manifest.case {
        if !case.expect_tables || !matches!(case.format.as_str(), "txt" | "csv") {
            continue;
        }
        let (input, _, sidecar) = case_paths(case);
        assert!(
            sidecar.is_file(),
            "case {} expects tables but has no sidecar: {}",
            case.id,
            sidecar.display()
        );
        assert!(
            input.is_file(),
            "missing input for case {}: {}",
            case.id,
            input.display()
        );
        let text = fs::read_to_string(&sidecar)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", sidecar.display()));
        let expected: ExpectedTables = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("failed to parse {}: {error}", sidecar.display()));
        let actual = collect_tables(&input, &case.format);
        let score = score_tables(&expected.tables, &actual);
        total.expected_cells += score.expected_cells;
        total.matched_cells += score.matched_cells;
        total.extra_cells += score.extra_cells;
        total.extra_rows += score.extra_rows;
        total.extra_tables += score.extra_tables;
        rows.push((case.id.clone(), score));
    }

    assert!(!rows.is_empty(), "no table completeness cases found");
    assert!(total.expected_cells > 0, "no expected table cells found");

    let ratio = total.completeness();
    println!("## Table completeness");
    println!();
    println!("| case | expected cells | matched cells |");
    println!("| --- | ---: | ---: |");
    for (id, score) in &rows {
        println!(
            "| {id} | {} | {} |",
            score.expected_cells, score.matched_cells
        );
    }
    println!();
    println!("Total completeness: {ratio:.4} (threshold 0.70)");
    println!(
        "{{\"total_completeness\": {ratio:.4}, \"expected_cells\": {}, \"matched_cells\": {}, \"extra_cells\": {}, \"extra_rows\": {}, \"extra_tables\": {}}}",
        total.expected_cells, total.matched_cells, total.extra_cells, total.extra_rows, total.extra_tables
    );
    assert!(
        ratio >= 0.70,
        "table completeness {ratio:.4} is below the 0.70 threshold"
    );
}

#[test]
fn missing_or_corrupted_golden_fails_instead_of_skipping() {
    let missing = corpus_root().join("txt").join("nonexistent.golden.md");
    let result = std::panic::catch_unwind(|| assert_golden_present("missing", &missing, false));
    assert!(result.is_err(), "missing golden must fail, not skip");

    let corrupted =
        std::panic::catch_unwind(|| assert_golden_matches("corrupted", b"expected", b"actual"));
    assert!(corrupted.is_err(), "corrupted golden must fail, not skip");

    // Blessing is still allowed locally, but never in CI.
    assert!(!bless_enabled_from_env(None, None));
    assert!(bless_enabled_from_env(Some(OsStr::new("1")), None));
    let bless_in_ci = std::panic::catch_unwind(|| {
        bless_enabled_from_env(Some(OsStr::new("1")), Some(OsStr::new("1")))
    });
    assert!(bless_in_ci.is_err(), "BLESS_GOLDEN in CI must panic");
}

#[test]
fn ci_workflow_does_not_bless_golden() {
    let workflow = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join(".github")
        .join("workflows")
        .join("ci.yml");
    let text = fs::read_to_string(&workflow)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", workflow.display()));
    let mut has_guard = false;
    for line in text.lines().filter(|line| line.contains("BLESS_GOLDEN")) {
        if line.contains("${BLESS_GOLDEN:-}") {
            has_guard = true;
        } else {
            assert!(
                !line.contains("BLESS_GOLDEN=")
                    && (line.contains("must not be set in CI")
                        || line.trim_start().starts_with('#')),
                "CI must never set BLESS_GOLDEN: {line}"
            );
        }
    }
    assert!(has_guard, "CI workflow must keep the BLESS_GOLDEN guard");
}

fn assert_table_row_pipes(markdown: &str, columns: usize) {
    let lines: Vec<&str> = markdown
        .lines()
        .filter(|line| line.starts_with('|'))
        .collect();
    assert!(!lines.is_empty(), "no table lines in {markdown:?}");
    for line in lines {
        assert_eq!(
            line.matches('|').count(),
            columns + 1,
            "broken {columns}-column row: {line:?}"
        );
    }
}

#[test]
fn regression_cases_hold_their_invariants() {
    // BF-04: outer pipes must not add phantom columns.
    let outer = convert_in_process(
        &corpus_root()
            .join("txt")
            .join("txt_27_outer_pipe_table.txt"),
        None,
    );
    let outer = String::from_utf8(outer).expect("utf8");
    assert!(outer.contains("| a | b |"), "{outer:?}");
    assert!(outer.contains("| --- | :---: |"), "{outer:?}");
    assert_eq!(outer.lines().count(), 4, "{outer:?}");
    assert_table_row_pipes(&outer, 2);

    // BF-05: a >8-row table in one raw paragraph stays one table.
    let long = convert_in_process(
        &corpus_root().join("txt").join("txt_28_table_long.txt"),
        None,
    );
    let long = String::from_utf8(long).expect("utf8");
    assert_eq!(long.lines().count(), 22, "{long:?}");
    for index in 0..20 {
        assert!(
            long.lines()
                .any(|line| line == format!("| row{index} | {index} |")),
            "missing row{index} in {long:?}"
        );
    }
    assert_table_row_pipes(&long, 2);

    // BF-07: multiline CSV cell renders as <br> without breaking the row.
    let csv = convert_in_process(
        &corpus_root().join("csv").join("csv_26_multiline_cell.csv"),
        None,
    );
    assert!(!csv.contains(&b'\r'));
    let csv = String::from_utf8(csv).expect("utf8");
    assert!(csv.contains("| Ann | line one<br>line two |"), "{csv:?}");
    assert_eq!(csv.lines().count(), 4, "{csv:?}");
    assert_table_row_pipes(&csv, 2);

    // BF-01: <pre><code class="language-..."> emits a fenced code block.
    let pre = convert_in_process(
        &corpus_root().join("html").join("html_25_pre_code.html"),
        None,
    );
    assert!(!pre.contains(&b'\r'));
    let pre = String::from_utf8(pre).expect("utf8");
    assert!(pre.starts_with("```rust\n"), "{pre:?}");
    assert!(pre.contains("    let x = 1 < 2;\n"), "{pre:?}");
    assert!(pre.contains("println!(\"{x}\");"), "{pre:?}");
    assert!(pre.contains("\n```\n\nafter"), "{pre:?}");
}

#[test]
fn long_table_is_chunked_by_row_limit_with_stable_metadata() {
    let mut csv = String::from("Name,Value\n");
    for index in 0..20 {
        csv.push_str(&format!("row{index},{index}\n"));
    }
    let source = ByteSource::from_cursor(csv.into_bytes());
    let options = ConvertOptions {
        format: Format::Csv,
        threads: 1,
        detect: DetectMode::Auto,
        html_selector: None,
        output: OutputTarget::Stdout,
        ..Default::default()
    };
    let decode_cfg = DecodeCfg {
        table_chunk_rows: 8,
        ..DecodeCfg::default()
    };
    let chunks = Arc::new(Mutex::new(Vec::<TableChunk>::new()));
    let sink = Arc::clone(&chunks);
    let registry = Arc::new(DecoderRegistry::new());
    let hooks = pipeline_hooks(&registry).with_work(Box::new(move |event: IrEvent| {
        if let IrEvent::TableChunk(chunk) = &event {
            sink.lock().expect("chunk sink lock").push(chunk.clone());
        }
        event
    }));
    let mut out = Vec::new();
    run_pipeline(
        source,
        None,
        &options,
        &decode_cfg,
        &DetectCfg::default(),
        hooks,
        &mut out,
    )
    .expect("pipeline succeeds");

    let chunks = chunks.lock().expect("chunk sink lock").clone();
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| chunk.rows.len())
            .collect::<Vec<_>>(),
        vec![8, 8, 4]
    );
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| (chunk.is_first, chunk.is_last))
            .collect::<Vec<_>>(),
        vec![(true, false), (false, false), (false, true)]
    );
    for chunk in &chunks {
        assert_eq!(chunk.header.len(), 2);
        assert_eq!(chunk.align.len(), 2);
        assert_eq!(chunk.annotations, chunks[0].annotations);
    }
    let mut validator = TableChunkValidator::new();
    for chunk in &chunks {
        validator
            .validate(&IrEvent::TableChunk(chunk.clone()))
            .expect("valid chunk protocol");
    }
    validator.finish().expect("table closed");
    let markdown = String::from_utf8(out).expect("utf8");
    assert_eq!(markdown.lines().count(), 22, "{markdown:?}");
    assert!(markdown.contains("| row19 | 19 |"), "{markdown:?}");
}
