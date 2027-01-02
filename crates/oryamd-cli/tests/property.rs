//! Property tests for the public MVP pipeline and IR invariants (6.4).

use std::collections::BTreeMap;
use std::sync::Arc;

use oryamd_core::{
    render, run_pipeline, AnnotationValue, Annotations, Block, BlockKind, ByteSource,
    ConvertOptions, DecodeCfg, DecodeError, DetectCfg, DetectMode, EncodingChoice, FileFormat,
    Format, IrEvent, OutputTarget, PipelineError, PipelineHooks, SourceKind, Span, TableChunk,
    TableChunkValidator, Unsupported, ANNOTATION_MERGED_CELLS, ANNOTATION_ORIGINAL_MARKER,
    ANNOTATION_SOURCE_SYNTAX, PARAGRAPH_MAX_BYTES,
};
use oryamd_decoders::{detect_format, format_id, DecoderRegistry};
use oryamd_detect::analyze;
use proptest::prelude::*;

const MAX_DOC_BYTES: usize = 16 * 1024;
const TABLE_DELIMITER_KEY: &str = "table_delimiter";
const TABLE_OUTER_PIPES_KEY: &str = "table_outer_pipes";
const ORIGINAL_TABLE_LINES_KEY: &str = "original_table_lines";

#[derive(Clone, Debug)]
struct Generated {
    bytes: Vec<u8>,
    order: Vec<char>,
    markers: Vec<ExpectedMarker>,
}

/// A structural annotation that must be present in the analyzed IR.
/// An empty `value` requires only the key to exist (e.g. HTML list markers
/// whose original token is empty while the annotation list length matches).
#[derive(Clone, Debug)]
struct ExpectedMarker {
    key: &'static str,
    value: &'static str,
}

fn non_ws(text: &str) -> Vec<char> {
    text.chars().filter(|ch| !ch.is_whitespace()).collect()
}

fn nonempty(text: &str) -> String {
    if non_ws(text).is_empty() {
        "x".to_owned()
    } else {
        text.to_owned()
    }
}

fn counts(order: &[char]) -> BTreeMap<char, usize> {
    let mut result = BTreeMap::new();
    for ch in order {
        *result.entry(*ch).or_insert(0) += 1;
    }
    result
}

fn missing_chars(
    expected: &BTreeMap<char, usize>,
    actual: &BTreeMap<char, usize>,
) -> Vec<(char, usize, usize)> {
    expected
        .iter()
        .filter_map(|(ch, expected)| {
            let found = actual.get(ch).copied().unwrap_or(0);
            (found < *expected).then_some((*ch, *expected, found))
        })
        .collect()
}

fn subsequence(needle: &[char], haystack: &[char]) -> bool {
    let mut position = 0usize;
    for expected in needle {
        match haystack[position..].iter().position(|ch| ch == expected) {
            Some(offset) => position += offset + 1,
            None => return false,
        }
    }
    true
}

fn pipeline_hooks(registry: &Arc<DecoderRegistry>) -> PipelineHooks {
    let format_registry = Arc::clone(registry);
    let decoder_registry = Arc::clone(registry);
    PipelineHooks::new(
        Box::new(move |head, path| detect_format(format_registry.as_slice(), path, head)),
        Box::new(move |src, file_format, cfg| {
            let id = format_id(file_format);
            let decoder = decoder_registry.get(id).ok_or_else(|| {
                DecodeError::Unsupported(Unsupported::Format(format!("no decoder for '{id}'")))
            })?;
            decoder.decode(src, cfg)
        }),
        Box::new(analyze),
    )
}

fn convert_ex(
    bytes: &[u8],
    format: Format,
    detect: DetectMode,
    threads: usize,
    encoding: EncodingChoice,
) -> Result<Vec<u8>, PipelineError> {
    let options = ConvertOptions {
        format,
        threads,
        detect,
        html_selector: None,
        output: OutputTarget::Stdout,
        ..Default::default()
    };
    let decode_cfg = DecodeCfg {
        encoding,
        ..DecodeCfg::default()
    };
    let detect_cfg = DetectCfg {
        mode: detect,
        ..DetectCfg::default()
    };
    let source = ByteSource::from_cursor(bytes.to_vec());
    let registry = Arc::new(DecoderRegistry::new());
    let mut out = Vec::new();
    run_pipeline(
        source,
        None,
        &options,
        &decode_cfg,
        &detect_cfg,
        pipeline_hooks(&registry),
        &mut out,
    )?;
    Ok(out)
}

fn convert(bytes: &[u8], format: Format, detect: DetectMode, threads: usize) -> Vec<u8> {
    convert_ex(bytes, format, detect, threads, EncodingChoice::Auto).expect("conversion succeeds")
}

fn resolve_format(bytes: &[u8], format: Format) -> FileFormat {
    match format {
        Format::Txt => FileFormat::Txt,
        Format::Csv => FileFormat::Csv,
        Format::Html => FileFormat::Html,
        Format::Auto => {
            let registry = DecoderRegistry::new();
            detect_format(registry.as_slice(), None, bytes).expect("auto format detection")
        }
    }
}

fn decoded_events(bytes: &[u8], format: Format, encoding: EncodingChoice) -> Vec<IrEvent> {
    let file_format = resolve_format(bytes, format);
    let registry = DecoderRegistry::new();
    let decoder = registry
        .get(format_id(file_format))
        .expect("decoder for resolved format");
    let cfg = DecodeCfg {
        encoding,
        ..DecodeCfg::default()
    };
    let stream = decoder
        .decode(ByteSource::from_cursor(bytes.to_vec()), &cfg)
        .expect("decode succeeds");
    stream
        .collect::<Result<Vec<_>, _>>()
        .expect("decoded events are valid")
}

fn analyzed_events(
    bytes: &[u8],
    format: Format,
    detect: DetectMode,
    encoding: EncodingChoice,
) -> Vec<IrEvent> {
    let events = decoded_events(bytes, format, encoding);
    analyze(
        Box::new(events.into_iter().map(Ok)),
        &DetectCfg {
            mode: detect,
            ..DetectCfg::default()
        },
    )
    .collect::<Result<Vec<_>, _>>()
    .expect("analyzed events are valid")
}

fn render_events(events: Vec<IrEvent>) -> Vec<u8> {
    let mut out = Vec::new();
    render(Box::new(events.into_iter().map(Ok)), &mut out).expect("render succeeds");
    out
}

fn add_text(text: &str, out: &mut BTreeMap<char, usize>) {
    for ch in text.chars().filter(|ch| !ch.is_whitespace()) {
        *out.entry(ch).or_insert(0) += 1;
    }
}

fn add_annotations(annotations: &Annotations, out: &mut BTreeMap<char, usize>) {
    for (key, value) in annotations {
        if key != ANNOTATION_ORIGINAL_MARKER
            && key != ANNOTATION_SOURCE_SYNTAX
            && key != TABLE_DELIMITER_KEY
        {
            continue;
        }
        match value {
            AnnotationValue::Str(text) => add_text(text, out),
            AnnotationValue::List(values) => {
                for value in values {
                    if let AnnotationValue::Str(text) = value {
                        add_text(text, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn add_spans(spans: &[Span], out: &mut BTreeMap<char, usize>) {
    for span in spans {
        match span {
            Span::Text(text) | Span::Code(text) => add_text(text, out),
            Span::Bold(inner) | Span::Italic(inner) => add_spans(inner, out),
            Span::Link { href, spans } => {
                add_text(href, out);
                add_spans(spans, out);
            }
        }
    }
}

fn add_block(block: &Block, out: &mut BTreeMap<char, usize>) {
    match &block.kind {
        BlockKind::Heading { spans, .. } | BlockKind::Paragraph { spans } => add_spans(spans, out),
        BlockKind::Table { header, rows, .. } => {
            add_spans(header, out);
            for row in rows {
                add_spans(row, out);
            }
        }
        BlockKind::List { items, .. } => {
            for item in items {
                add_block_chars(&item.blocks, out);
            }
        }
        BlockKind::CodeBlock { text, .. } => add_text(text, out),
        BlockKind::Quote { blocks } => add_block_chars(blocks, out),
        BlockKind::Rule => {}
        BlockKind::Image { alt, .. } => add_text(alt, out),
        BlockKind::Unknown { raw, .. } => add_text(raw, out),
    }
    add_annotations(&block.annotations, out);
}

fn add_block_chars(blocks: &[Block], out: &mut BTreeMap<char, usize>) {
    for block in blocks {
        add_block(block, out);
    }
}

fn ir_chars(events: &[IrEvent]) -> BTreeMap<char, usize> {
    let mut out = BTreeMap::new();
    for event in events {
        match event {
            IrEvent::Block(block) => add_block(block, &mut out),
            IrEvent::TableChunk(table) => {
                add_spans(&table.header, &mut out);
                for row in &table.rows {
                    add_spans(row, &mut out);
                }
                add_annotations(&table.annotations, &mut out);
            }
        }
    }
    out
}

fn span_order(spans: &[Span], out: &mut Vec<char>) {
    for span in spans {
        match span {
            Span::Text(text) | Span::Code(text) => out.extend(non_ws(text)),
            Span::Bold(inner) | Span::Italic(inner) => span_order(inner, out),
            Span::Link { href, spans } => {
                span_order(spans, out);
                out.extend(non_ws(href));
            }
        }
    }
}

fn block_order(block: &Block, out: &mut Vec<char>) {
    match &block.kind {
        BlockKind::Heading { spans, .. } | BlockKind::Paragraph { spans } => span_order(spans, out),
        BlockKind::Table { header, rows, .. } => {
            span_order(header, out);
            for row in rows {
                span_order(row, out);
            }
        }
        BlockKind::List { items, .. } => {
            for item in items {
                for inner in &item.blocks {
                    block_order(inner, out);
                }
            }
        }
        BlockKind::CodeBlock { text, .. } => out.extend(non_ws(text)),
        BlockKind::Quote { blocks } => {
            for inner in blocks {
                block_order(inner, out);
            }
        }
        BlockKind::Rule => {}
        BlockKind::Image { alt, .. } => out.extend(non_ws(alt)),
        BlockKind::Unknown { raw, .. } => out.extend(non_ws(raw)),
    }
}

fn ir_order(events: &[IrEvent]) -> Vec<char> {
    let mut out = Vec::new();
    for event in events {
        match event {
            IrEvent::Block(block) => block_order(block, &mut out),
            IrEvent::TableChunk(table) => {
                if table.is_first {
                    span_order(&table.header, &mut out);
                }
                for row in &table.rows {
                    span_order(row, &mut out);
                }
            }
        }
    }
    out
}

fn arb_char() -> impl Strategy<Value = char> {
    prop_oneof![
        14 => prop::char::range('a', 'z'),
        6 => prop::char::range('A', 'Z'),
        10 => prop::char::range('а', 'я'),
        5 => prop::char::range('А', 'Я'),
        4 => prop_oneof![Just('🎉'), Just('😀'), Just('🦀'), Just('𝄞')],
        10 => prop_oneof![
            Just('*'), Just('_'), Just('|'), Just('#'), Just('<'), Just('>'), Just('\\'),
            Just('&'), Just('"'), Just('\''), Just(':'), Just('-'), Just('='), Just('.'),
            Just('['), Just(']'), Just('('), Just(')'),
        ],
        6 => prop_oneof![Just(' '), Just('\t'), Just('\n'), Just('\r')],
    ]
}

fn arb_text(max_chars: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(arb_char(), 0..max_chars).prop_map(|chars| chars.into_iter().collect())
}

fn arb_txt_document() -> impl Strategy<Value = Generated> {
    prop::collection::vec((0u8..6, arb_text(32)), 0..12).prop_map(|lines| {
        let mut text = String::new();
        let mut order = Vec::new();
        for (index, (kind, body)) in lines.iter().enumerate() {
            if index > 0 {
                text.push_str(if index % 3 == 0 { "\n\n" } else { "\n" });
            }
            let body = if *kind == 5 {
                nonempty(body)
            } else {
                body.clone()
            };
            // Pipe characters in generated bodies may become structural table
            // delimiters; cell text and compact metadata are checked instead.
            order.extend(non_ws(&body).into_iter().filter(|ch| *ch != '|'));
            match kind {
                0 => text.push_str(&body),
                1 => {
                    text.push_str("# ");
                    text.push_str(&body);
                }
                2 => {
                    text.push_str("- ");
                    text.push_str(&body);
                }
                3 => {
                    text.push_str("1. ");
                    text.push_str(&body);
                }
                4 => {
                    text.push_str("- [x] ");
                    text.push_str(&body);
                }
                _ => {
                    text.push_str("h1|h2|h3\n");
                    text.push_str(&body);
                    text.push_str("\n1|2|3\n4|5|6");
                }
            }
        }
        Generated {
            bytes: text.into_bytes(),
            order,
            markers: Vec::new(),
        }
    })
}

fn arb_csv_cell() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            12 => prop::char::range('a', 'z'),
            8 => prop::char::range('а', 'я'),
            4 => prop_oneof![Just('🎉'), Just('😀')],
            8 => prop_oneof![
                Just('*'), Just('|'), Just('#'), Just('<'), Just('>'), Just('\\'), Just('&'),
                Just('"'), Just('\''), Just(' '), Just('\t'), Just('\n'),
            ],
        ],
        0..12,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

fn csv_cell(cell: &str, delimiter: char) -> String {
    if cell.contains(delimiter) || cell.contains('"') || cell.contains('\n') || cell.contains('\r')
    {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_owned()
    }
}

fn arb_csv_document() -> impl Strategy<Value = Generated> {
    (
        prop_oneof![Just(','), Just(';'), Just('\t')],
        prop::collection::vec((arb_csv_cell(), arb_csv_cell(), arb_csv_cell()), 1..6),
    )
        .prop_map(|(delimiter, rows)| {
            let mut text = String::new();
            let mut order = Vec::new();
            for (index, header) in ["h1", "h2", "h3"].iter().enumerate() {
                if index > 0 {
                    text.push(delimiter);
                }
                text.push_str(header);
                order.extend(non_ws(header));
            }
            text.push('\n');
            for row in &rows {
                let first = nonempty(&row.0);
                for (index, cell) in [&first, &row.1, &row.2].iter().enumerate() {
                    if index > 0 {
                        text.push(delimiter);
                    }
                    text.push_str(&csv_cell(cell, delimiter));
                    order.extend(non_ws(cell));
                }
                text.push('\n');
            }
            Generated {
                bytes: text.into_bytes(),
                order,
                markers: Vec::new(),
            }
        })
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Generates text that always contains the markup-significant characters
/// (`<`, `>`, `"`, `'`, `&`) so HTML owners of those characters are exercised
/// in text, `href`, `alt`, tables and `pre`/`code`.
fn arb_html_owner_text(max_chars: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            6 => prop_oneof![Just('<'), Just('>'), Just('"'), Just('\''), Just('&')],
            10 => prop::char::range('a', 'z'),
            6 => prop::char::range('а', 'я'),
            3 => prop_oneof![Just(' '), Just('\n'), Just('\t'), Just('🎉')],
        ],
        0..max_chars,
    )
    .prop_map(|mut chars| {
        for (index, owner) in ['<', '>', '"', '\'', '&'].iter().enumerate() {
            let position = (index * 3 + 1).min(chars.len());
            chars.insert(position, *owner);
        }
        chars.into_iter().collect()
    })
}

fn arb_html_fragment() -> impl Strategy<Value = (String, Vec<char>)> {
    (
        0u8..12,
        arb_html_owner_text(18),
        arb_html_owner_text(10),
        arb_html_owner_text(10),
    )
        .prop_map(|(kind, text, href, alt)| {
            let text = if matches!(kind, 4 | 6 | 9 | 10 | 11) {
                nonempty(&text)
            } else {
                text
            };
            let href = if matches!(kind, 9 | 11) {
                nonempty(&href)
            } else {
                href
            };
            let mut order = non_ws(&text);
            match kind {
                4 => order.extend(non_ws(&href)),
                5 => order = non_ws(&alt),
                9 | 11 => order.extend(non_ws(&href)),
                _ => {}
            }
            let text = escape_html(&text);
            let href = escape_html(&href);
            let alt = escape_html(&alt);
            let fragment = match kind {
                0 => format!("<p>{text}</p>"),
                1 => format!("<h2>{text}</h2>"),
                2 => format!("<ul><li>{text}</li><li>{text}</li></ul>"),
                3 => format!("<ol><li>{text}</li></ol>"),
                4 => format!("<a href=\"{href}\">{text}</a>"),
                5 => format!("<img src=\"x\" alt=\"{alt}\">"),
                6 => format!("<table><tr><th>{text}</th><td>{text}</td></tr></table>"),
                7 => format!("<pre><code>{text}</code></pre>"),
                8 => format!("<unknown>{text}</unknown>"),
                9 => format!("<table><tr><th>{text}</th></tr><tr><td>{text}<br>{href}</td></tr></table>"),
                10 => format!("<pre><code class=\"language-rust\">{text}</code></pre>"),
                _ => format!("<table><tr><th colspan=\"2\">{text}</th></tr><tr><td>{text}</td><td>{href}</td></tr></table>"),
            };
            (fragment, order)
        })
}

fn arb_html_document() -> impl Strategy<Value = Generated> {
    prop::collection::vec(arb_html_fragment(), 0..6).prop_map(|fragments| {
        let mut bytes = Vec::new();
        let mut order = Vec::new();
        for (fragment, mut chars) in fragments {
            bytes.extend_from_slice(fragment.as_bytes());
            order.append(&mut chars);
        }
        Generated {
            bytes,
            order,
            markers: Vec::new(),
        }
    })
}

fn arb_table_document() -> impl Strategy<Value = Generated> {
    (
        (arb_text(8), arb_text(8), arb_text(8)),
        prop::collection::vec((arb_text(8), arb_text(8), arb_text(8)), 2..6),
    )
        .prop_map(|(header, rows)| {
            let header = [
                nonempty(&header.0),
                nonempty(&header.1),
                nonempty(&header.2),
            ];
            let mut order = Vec::new();
            for cell in &header {
                order.extend(non_ws(cell));
            }
            let mut lines = vec![
                format!("{}|{}|{}", header[0], header[1], header[2]),
                "---|---|---".to_owned(),
            ];
            for row in &rows {
                let cells = [nonempty(&row.0), nonempty(&row.1), nonempty(&row.2)];
                lines.push(format!("{}|{}|{}", cells[0], cells[1], cells[2]));
                for cell in &cells {
                    order.extend(non_ws(cell));
                }
            }
            Generated {
                bytes: lines.join("\n").into_bytes(),
                order,
                markers: Vec::new(),
            }
        })
}

fn arb_any_document() -> impl Strategy<Value = (Format, Generated)> {
    prop_oneof![
        arb_txt_document().prop_map(|doc| (Format::Txt, doc)),
        arb_csv_document().prop_map(|doc| (Format::Csv, doc)),
        arb_html_document().prop_map(|doc| (Format::Html, doc)),
    ]
    .prop_filter("document exceeds 16 KiB", |(_, doc)| {
        doc.bytes.len() <= MAX_DOC_BYTES
    })
}

fn annotation_value_matches(value: &AnnotationValue, expected: &str) -> bool {
    match value {
        AnnotationValue::Str(text) => text == expected,
        AnnotationValue::List(values) => values
            .iter()
            .any(|value| annotation_value_matches(value, expected)),
        AnnotationValue::Bool(flag) => expected == flag.to_string(),
        _ => false,
    }
}

fn annotation_matches(annotations: &Annotations, marker: &ExpectedMarker) -> bool {
    match annotations.get(marker.key) {
        None => false,
        Some(_) if marker.value.is_empty() => true,
        Some(value) => annotation_value_matches(value, marker.value),
    }
}

fn assert_expected_markers(events: &[IrEvent], markers: &[ExpectedMarker]) {
    let annotations: Vec<&Annotations> = events
        .iter()
        .map(|event| match event {
            IrEvent::Block(block) => &block.annotations,
            IrEvent::TableChunk(chunk) => &chunk.annotations,
        })
        .collect();
    for marker in markers {
        assert!(
            annotations
                .iter()
                .any(|map| annotation_matches(map, marker)),
            "missing annotation {}={:?} in {:?}",
            marker.key,
            marker.value,
            events
        );
    }
}

fn spans_text(spans: &[Span]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            Span::Text(text) | Span::Code(text) => out.push_str(text),
            Span::Bold(inner) | Span::Italic(inner) => out.push_str(&spans_text(inner)),
            Span::Link { href, spans } => {
                out.push_str(&spans_text(spans));
                out.push_str(href);
            }
        }
    }
    out
}

fn table_cell_texts(chunk: &TableChunk) -> Vec<String> {
    chunk
        .header
        .iter()
        .map(|cell| spans_text(std::slice::from_ref(cell)))
        .chain(chunk.rows.iter().flat_map(|row| {
            row.iter()
                .map(|cell| spans_text(std::slice::from_ref(cell)))
        }))
        .collect()
}

fn assert_valid_table_chunks(events: &[IrEvent]) {
    let mut validator = TableChunkValidator::new();
    for event in events {
        validator.validate(event).expect("valid chunk protocol");
    }
    validator.finish().expect("table closed");
}

fn arb_word() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::char::range('a', 'z'), 1..5)
        .prop_map(|chars| chars.into_iter().collect())
}

fn arb_txt_marker_fragment() -> impl Strategy<Value = (String, Vec<char>, Vec<ExpectedMarker>)> {
    (0u8..5, arb_word()).prop_map(|(kind, word)| {
        let chars = non_ws(&word);
        match kind {
            0 => (
                format!("Title{word}\n==="),
                chars,
                vec![ExpectedMarker {
                    key: ANNOTATION_SOURCE_SYNTAX,
                    value: "===",
                }],
            ),
            1 => (
                format!("- {word}\n  - {word}\n- {word}"),
                chars
                    .iter()
                    .copied()
                    .cycle()
                    .take(chars.len() * 3)
                    .collect(),
                vec![ExpectedMarker {
                    key: ANNOTATION_ORIGINAL_MARKER,
                    value: "-",
                }],
            ),
            2 => (
                format!("- [x] {word}\n- [ ] {word}"),
                chars
                    .iter()
                    .copied()
                    .cycle()
                    .take(chars.len() * 2)
                    .collect(),
                vec![
                    ExpectedMarker {
                        key: ANNOTATION_ORIGINAL_MARKER,
                        value: "- [x]",
                    },
                    ExpectedMarker {
                        key: ANNOTATION_ORIGINAL_MARKER,
                        value: "- [ ]",
                    },
                ],
            ),
            3 => (
                format!("1. {word}\n2. {word}"),
                chars
                    .iter()
                    .copied()
                    .cycle()
                    .take(chars.len() * 2)
                    .collect(),
                vec![
                    ExpectedMarker {
                        key: ANNOTATION_ORIGINAL_MARKER,
                        value: "1.",
                    },
                    ExpectedMarker {
                        key: ANNOTATION_ORIGINAL_MARKER,
                        value: "2.",
                    },
                ],
            ),
            _ => (
                format!("| a | b |\n| --- | :---: |\n| {word} | {word} |\n| c | d |"),
                chars
                    .iter()
                    .copied()
                    .cycle()
                    .take(chars.len() * 2)
                    .chain(['a', 'b', 'c', 'd'])
                    .collect(),
                vec![
                    ExpectedMarker {
                        key: ANNOTATION_SOURCE_SYNTAX,
                        value: "| --- | :---: |",
                    },
                    ExpectedMarker {
                        key: TABLE_DELIMITER_KEY,
                        value: "|",
                    },
                    ExpectedMarker {
                        key: TABLE_OUTER_PIPES_KEY,
                        value: "true",
                    },
                ],
            ),
        }
    })
}

fn arb_html_marker_fragment() -> impl Strategy<Value = (String, Vec<char>, Vec<ExpectedMarker>)> {
    (0u8..3, arb_word()).prop_map(|(kind, word)| {
        let chars = non_ws(&word);
        match kind {
            0 => (
                format!("<ul><li>{word}</li><li>{word}</li></ul>"),
                chars
                    .iter()
                    .copied()
                    .cycle()
                    .take(chars.len() * 2)
                    .collect(),
                vec![ExpectedMarker {
                    key: ANNOTATION_ORIGINAL_MARKER,
                    value: "",
                }],
            ),
            1 => (
                format!(
                    "<table><tr><th colspan=\"2\">{word}</th></tr>\
                     <tr><td>{word}</td><td>{word}</td></tr></table>"
                ),
                chars
                    .iter()
                    .copied()
                    .cycle()
                    .take(chars.len() * 3)
                    .collect(),
                vec![ExpectedMarker {
                    key: ANNOTATION_MERGED_CELLS,
                    value: "",
                }],
            ),
            _ => (
                format!("<pre><code class=\"language-rust\">{word}</code></pre>"),
                chars,
                Vec::new(),
            ),
        }
    })
}

fn arb_annotated_document() -> impl Strategy<Value = (Format, Generated)> {
    prop_oneof![
        prop::collection::vec(arb_txt_marker_fragment(), 1..5).prop_map(|fragments| {
            let mut text = String::new();
            let mut order = Vec::new();
            let mut markers = Vec::new();
            for (fragment, chars, expected) in fragments {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&fragment);
                order.extend(chars);
                markers.extend(expected);
            }
            (
                Format::Txt,
                Generated {
                    bytes: text.into_bytes(),
                    order,
                    markers,
                },
            )
        }),
        prop::collection::vec(arb_html_marker_fragment(), 1..4).prop_map(|fragments| {
            let mut bytes = Vec::new();
            let mut order = Vec::new();
            let mut markers = Vec::new();
            for (fragment, chars, expected) in fragments {
                bytes.extend_from_slice(fragment.as_bytes());
                order.extend(chars);
                markers.extend(expected);
            }
            (
                Format::Html,
                Generated {
                    bytes,
                    order,
                    markers,
                },
            )
        }),
    ]
}

fn arb_table_cell_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            10 => prop::char::range('a', 'z'),
            6 => prop::char::range('а', 'я'),
            4 => prop_oneof![
                Just('<'), Just('>'), Just('"'), Just('\''), Just('&'),
                Just('*'), Just('_'), Just('#'), Just('\\'),
            ],
        ],
        1..7,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

/// Generates a table with known cell contents and structural markers for
/// txt/csv/html. Returns the format, bytes, expected cell texts and markers.
fn arb_marked_table() -> impl Strategy<Value = (Format, Vec<u8>, Vec<String>, Vec<ExpectedMarker>)>
{
    (
        prop_oneof![Just(0u8), Just(1), Just(2)],
        arb_table_cell_text(),
        arb_table_cell_text(),
        arb_table_cell_text(),
        arb_table_cell_text(),
    )
        .prop_map(|(kind, h1, h2, c1, c2)| {
            let cells = vec![h1.clone(), h2.clone(), c1.clone(), c2.clone()];
            match kind {
                0 => (
                    Format::Txt,
                    format!("| {h1} | {h2} |\n| --- | --- |\n| {c1} | {c2} |\n| x | y |")
                        .into_bytes(),
                    cells.into_iter().chain(["x".into(), "y".into()]).collect(),
                    vec![
                        ExpectedMarker {
                            key: ANNOTATION_SOURCE_SYNTAX,
                            value: "| --- | --- |",
                        },
                        ExpectedMarker {
                            key: TABLE_DELIMITER_KEY,
                            value: "|",
                        },
                        ExpectedMarker {
                            key: TABLE_OUTER_PIPES_KEY,
                            value: "true",
                        },
                    ],
                ),
                1 => (
                    Format::Csv,
                    format!(
                        "{},{}\n{},{}\n{},{}",
                        csv_cell(&h1, ','),
                        csv_cell(&h2, ','),
                        csv_cell(&c1, ','),
                        csv_cell(&c2, ','),
                        csv_cell("x", ','),
                        csv_cell("y", ','),
                    )
                    .into_bytes(),
                    cells.into_iter().chain(["x".into(), "y".into()]).collect(),
                    Vec::new(),
                ),
                _ => (
                    Format::Html,
                    format!(
                        "<table><tr><th colspan=\"2\">{h1}</th></tr>\
                         <tr><td>{h2}</td><td>{c1}</td></tr>\
                         <tr><td>{c2}</td><td>x</td></tr></table>",
                        h1 = escape_html(&h1),
                        h2 = escape_html(&h2),
                        c1 = escape_html(&c1),
                        c2 = escape_html(&c2),
                    )
                    .into_bytes(),
                    cells.into_iter().chain(["x".into()]).collect(),
                    vec![ExpectedMarker {
                        key: ANNOTATION_MERGED_CELLS,
                        value: "",
                    }],
                ),
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn source_to_ir_preserves_non_whitespace_chars((format, doc) in arb_any_document()) {
        let events = analyzed_events(&doc.bytes, format, DetectMode::Auto, EncodingChoice::Auto);
        let missing = missing_chars(&counts(&doc.order), &ir_chars(&events));
        prop_assert!(
            missing.is_empty(),
            "missing {missing:?} from {:?}",
            String::from_utf8_lossy(&doc.bytes)
        );
    }

    #[test]
    fn ir_to_markdown_preserves_non_whitespace_chars((format, doc) in arb_any_document()) {
        let events = analyzed_events(&doc.bytes, format.clone(), DetectMode::Auto, EncodingChoice::Auto);
        let expected = ir_order(&events);
        let output = convert(&doc.bytes, format, DetectMode::Auto, 1);
        let markdown = String::from_utf8(output).expect("markdown is utf8");
        prop_assert!(!markdown.contains('\r'), "CR leaked into {:?}", markdown);
        prop_assert!(
            subsequence(&expected, &non_ws(&markdown)),
            "expected {:?} in {:?}",
            expected,
            markdown
        );
    }

    #[test]
    fn threads_do_not_change_output((format, doc) in arb_any_document()) {
        let single = convert(&doc.bytes, format.clone(), DetectMode::Auto, 1);
        let parallel = convert(&doc.bytes, format, DetectMode::Auto, 4);
        prop_assert_eq!(single, parallel);
    }

    #[test]
    fn detect_off_preserves_structure_and_chars((format, doc) in arb_any_document()) {
        let raw = decoded_events(&doc.bytes, format.clone(), EncodingChoice::Auto);
        let off = analyzed_events(&doc.bytes, format.clone(), DetectMode::Off, EncodingChoice::Auto);
        prop_assert_eq!(format!("{raw:?}"), format!("{off:?}"));
        let expected = ir_order(&off);
        let markdown = String::from_utf8(convert(&doc.bytes, format, DetectMode::Off, 1))
            .expect("markdown is utf8");
        prop_assert!(
            subsequence(&expected, &non_ws(&markdown)),
            "expected {:?} in {:?}",
            expected,
            markdown
        );
    }

    #[test]
    fn analyze_is_idempotent((format, doc) in arb_any_document()) {
        let once = analyzed_events(&doc.bytes, format, DetectMode::Auto, EncodingChoice::Auto);
        let twice = analyze(
            Box::new(once.clone().into_iter().map(Ok)),
            &DetectCfg::default(),
        )
        .collect::<Result<Vec<_>, _>>()
        .expect("second analysis succeeds");
        prop_assert_eq!(format!("{once:?}"), format!("{twice:?}"));
        prop_assert_eq!(render_events(once), render_events(twice));
    }

    #[test]
    fn table_and_column_order_is_stable(doc in arb_table_document()) {
        let single = convert(&doc.bytes, Format::Txt, DetectMode::Auto, 1);
        let parallel = convert(&doc.bytes, Format::Txt, DetectMode::Auto, 4);
        prop_assert_eq!(&single, &parallel);
        let table_lines = |bytes: &[u8]| -> Vec<String> {
            String::from_utf8_lossy(bytes)
                .lines()
                .filter(|line| line.contains('|'))
                .map(str::to_owned)
                .collect()
        };
        prop_assert!(!table_lines(&single).is_empty());
        prop_assert_eq!(table_lines(&single), table_lines(&parallel));
    }

    #[test]
    fn structural_markers_keep_source_annotations((format, doc) in arb_annotated_document()) {
        let events = analyzed_events(&doc.bytes, format.clone(), DetectMode::Auto, EncodingChoice::Auto);
        let missing = missing_chars(&counts(&doc.order), &ir_chars(&events));
        prop_assert!(
            missing.is_empty(),
            "missing {missing:?} from {:?}",
            String::from_utf8_lossy(&doc.bytes)
        );
        assert_expected_markers(&events, &doc.markers);
        let expected = ir_order(&events);
        let markdown = String::from_utf8(convert(&doc.bytes, format, DetectMode::Auto, 1))
            .expect("markdown is utf8");
        prop_assert!(!markdown.contains('\r'));
        prop_assert!(subsequence(&expected, &non_ws(&markdown)));
    }

    #[test]
    fn table_cells_and_annotations_are_preserved((format, bytes, expected_cells, markers)
        in arb_marked_table())
    {
        let events = analyzed_events(&bytes, format, DetectMode::Auto, EncodingChoice::Auto);
        let chunks: Vec<&TableChunk> = events
            .iter()
            .filter_map(|event| match event {
                IrEvent::TableChunk(chunk) => Some(chunk),
                IrEvent::Block(_) => None,
            })
            .collect();
        prop_assert!(!chunks.is_empty(), "no table chunk in {:?}", String::from_utf8_lossy(&bytes));
        assert_valid_table_chunks(&events);

        let flat: String = chunks
            .iter()
            .flat_map(|chunk| table_cell_texts(chunk))
            .collect::<Vec<_>>()
            .join("");
        let flat_chars = non_ws(&flat);
        for cell in &expected_cells {
            prop_assert!(
                subsequence(&non_ws(cell), &flat_chars),
                "cell {cell:?} missing from {:?}",
                table_cell_texts(chunks[0])
            );
        }
        for chunk in &chunks {
            prop_assert!(!chunk.annotations.contains_key(ORIGINAL_TABLE_LINES_KEY));
            prop_assert_eq!(&chunk.annotations, &chunks[0].annotations);
        }
        assert_expected_markers(&events, &markers);
    }
}

#[test]
fn empty_input_converts_to_empty_output() {
    for format in [Format::Txt, Format::Csv, Format::Html] {
        let output = convert_ex(
            b"",
            format.clone(),
            DetectMode::Auto,
            1,
            EncodingChoice::Auto,
        )
        .unwrap_or_else(|error| panic!("{format:?} empty input: {error}"));
        assert!(
            output.is_empty(),
            "{format:?} produced {:?}",
            String::from_utf8_lossy(&output)
        );
    }
}

#[test]
fn whitespace_only_input_has_no_content() {
    for format in [Format::Txt, Format::Csv, Format::Html] {
        let output = convert(b" \t\n\r\n  ", format.clone(), DetectMode::Auto, 1);
        let text = String::from_utf8(output).expect("markdown is utf8");
        assert!(
            text.chars()
                .all(|ch| ch.is_whitespace() || ch == '|' || ch == '-'),
            "{format:?}: {text:?}"
        );
        assert!(!text.contains('\r'), "{format:?}: {text:?}");
    }
}

fn assert_table_lines_consistent(markdown: &str, columns: usize) {
    let mut checked = 0usize;
    for line in markdown.lines().filter(|line| line.starts_with('|')) {
        let pipes = line
            .char_indices()
            .filter(|(index, ch)| *ch == '|' && !line[..*index].ends_with('\\'))
            .count();
        assert_eq!(pipes, columns + 1, "broken table row: {line:?}");
        checked += 1;
    }
    assert!(checked >= 3, "expected a full table in {markdown:?}");
}

#[test]
fn multiline_cells_in_csv_and_html_do_not_break_tables() {
    let csv = b"name,note\r\nAnn,\"line one\r\nline two\"\r\nBob,plain\r\n";
    let output = convert(csv, Format::Csv, DetectMode::Auto, 1);
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(!text.contains('\r'), "{text:?}");
    assert!(text.contains("| Ann | line one<br>line two |"), "{text:?}");
    assert!(text.contains("| Bob | plain |"), "{text:?}");
    assert_table_lines_consistent(&text, 2);

    let html = b"<table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>x<br>y</td></tr></table>";
    let output = convert(html, Format::Html, DetectMode::Auto, 1);
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(!text.contains('\r'), "{text:?}");
    assert!(text.contains("| 1 | x<br>y |"), "{text:?}");
    assert_table_lines_consistent(&text, 2);
}

#[test]
fn single_character_input_is_preserved() {
    for (format, bytes) in [
        (Format::Txt, "ю".as_bytes()),
        (Format::Csv, b"a".as_slice()),
        (Format::Html, "🎉".as_bytes()),
    ] {
        let output = convert(bytes, format.clone(), DetectMode::Auto, 1);
        let text = String::from_utf8(output).expect("markdown is utf8");
        let expected = non_ws(&String::from_utf8_lossy(bytes));
        assert!(
            subsequence(&expected, &non_ws(&text)),
            "{format:?}: {text:?}"
        );
    }
}

#[test]
fn utf8_split_between_io_chunks_is_preserved() {
    let mut bytes = vec![b'a'; 8191];
    bytes.extend_from_slice("🎉tail".as_bytes());
    let output = convert(&bytes, Format::Txt, DetectMode::Auto, 1);
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(text.contains('🎉'), "{text:?}");
}

#[test]
fn bom_is_stripped() {
    let mut bytes = b"\xef\xbb\xbf".to_vec();
    bytes.extend_from_slice("Привет".as_bytes());
    let output = convert(&bytes, Format::Txt, DetectMode::Auto, 1);
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(!text.contains('\u{feff}'), "{text:?}");
    assert!(text.contains("Привет"), "{text:?}");
}

#[test]
fn crlf_is_normalized_to_lf() {
    let output = convert(b"first\r\nsecond\r\n", Format::Txt, DetectMode::Auto, 1);
    assert!(!output.contains(&b'\r'));
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(text.contains("first\nsecond"), "{text:?}");
}

#[test]
fn windows1251_input_is_preserved() {
    let bytes = b"\xcf\xf0\xe8\xe2\xe5\xf2";
    let output = convert_ex(
        bytes,
        Format::Txt,
        DetectMode::Auto,
        1,
        EncodingChoice::Windows1251,
    )
    .expect("windows-1251 conversion");
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(text.contains("Привет"), "{text:?}");
}

#[test]
fn backticks_inside_code_block_are_preserved() {
    let output = convert(
        b"<pre><code>a```b</code></pre>",
        Format::Html,
        DetectMode::Auto,
        1,
    );
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(subsequence(&non_ws("a```b"), &non_ws(&text)), "{text:?}");
}

#[test]
fn pipe_inside_csv_cell_is_preserved() {
    let output = convert(b"h1,h2\n\"a|b\",c\n", Format::Csv, DetectMode::Auto, 1);
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(subsequence(&non_ws("a|b"), &non_ws(&text)), "{text:?}");
}

#[test]
fn multiline_unknown_raw_is_preserved() {
    let block = Block::new(
        BlockKind::Unknown {
            raw: "line one\nline two\nline three".to_owned(),
            hint: None,
        },
        SourceKind::Raw,
    );
    let events = vec![Ok(IrEvent::Block(block))];
    let mut out = Vec::new();
    render(Box::new(events.into_iter()), &mut out).expect("render succeeds");
    let text = String::from_utf8(out).expect("markdown is utf8");
    for line in ["line one", "line two", "line three"] {
        assert!(text.contains(line), "{text:?}");
    }
}

#[test]
fn malformed_csv_and_html_never_panic() {
    let samples: [&[u8]; 4] = [
        b"a,\"unterminated\n1,2",
        b"a,b,c\n1,2,3,4,5",
        b"<table><tr><td>unclosed",
        b"<a href=\"broken<span>x",
    ];
    for bytes in samples {
        let _ = convert_ex(
            bytes,
            Format::Csv,
            DetectMode::Auto,
            1,
            EncodingChoice::Auto,
        );
        let _ = convert_ex(
            bytes,
            Format::Html,
            DetectMode::Auto,
            1,
            EncodingChoice::Auto,
        );
    }
}

#[test]
#[ignore = "large synthetic input"]
fn paragraph_over_limit_is_preserved() {
    let line = "ю".repeat(PARAGRAPH_MAX_BYTES / 2 + 3);
    let output = convert(line.as_bytes(), Format::Txt, DetectMode::Auto, 1);
    let text = String::from_utf8(output).expect("markdown is utf8");
    assert!(
        text.matches('ю').count() >= PARAGRAPH_MAX_BYTES / 2,
        "lost characters in oversized paragraph"
    );
}
