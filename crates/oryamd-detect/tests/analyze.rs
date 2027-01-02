//! Streaming behavior and preservation tests for `oryamd-detect::analyze`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use oryamd_core::{
    Align, AnnotationValue, Annotations, Block, BlockKind, DecodeError, DetectCfg, DetectMode,
    IrEvent, IrStream, SourceKind, Span, TableChunk, TableChunkValidator,
    ANNOTATION_ORIGINAL_MARKER, ANNOTATION_RULE, ANNOTATION_SOURCE_SYNTAX,
};
use proptest::prelude::*;

use oryamd_detect::analyze;

fn stream(events: Vec<IrEvent>) -> IrStream {
    Box::new(events.into_iter().map(Ok))
}

fn raw(text: &str) -> IrEvent {
    IrEvent::Block(Block::new(
        BlockKind::Paragraph {
            spans: vec![Span::Text(text.to_owned())],
        },
        SourceKind::Raw,
    ))
}

fn native(text: &str) -> IrEvent {
    IrEvent::Block(Block::new(
        BlockKind::Paragraph {
            spans: vec![Span::Text(text.to_owned())],
        },
        SourceKind::Native,
    ))
}

fn collected(input: IrStream, mode: DetectMode) -> Vec<IrEvent> {
    analyze(
        input,
        &DetectCfg {
            mode,
            ..Default::default()
        },
    )
    .map(|event| event.expect("detector must not fail on valid IR"))
    .collect()
}

fn chunk(id: u64, header: &[&str]) -> IrEvent {
    IrEvent::TableChunk(TableChunk {
        table_id: id,
        source: SourceKind::Native,
        header: header
            .iter()
            .map(|value| Span::Text((*value).to_owned()))
            .collect(),
        rows: vec![vec![Span::Text("x".into()); header.len()]],
        align: vec![Align::None; header.len()],
        is_first: true,
        is_last: true,
        annotations: Default::default(),
    })
}

fn spans_chars(spans: &[Span]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            Span::Text(text) | Span::Code(text) => out.push_str(text),
            Span::Bold(inner) | Span::Italic(inner) => out.push_str(&spans_chars(inner)),
            Span::Link { spans: inner, .. } => out.push_str(&spans_chars(inner)),
        }
    }
    out
}

fn block_chars(block: &Block) -> String {
    match &block.kind {
        BlockKind::Paragraph { spans } => spans_chars(spans),
        BlockKind::Heading { spans, .. } => {
            let mut out = spans_chars(spans);
            if let Some(AnnotationValue::Str(syntax)) =
                block.annotations.get(ANNOTATION_SOURCE_SYNTAX)
            {
                out.push_str(syntax);
            }
            out
        }
        BlockKind::List { items, .. } => {
            let mut out = String::new();
            let markers = block.annotations.get(ANNOTATION_ORIGINAL_MARKER);
            for (index, item) in items.iter().enumerate() {
                if let Some(AnnotationValue::List(values)) = markers {
                    if let Some(AnnotationValue::Str(marker)) = values.get(index) {
                        out.push_str(marker);
                    }
                }
                for inner in &item.blocks {
                    out.push_str(&block_chars(inner));
                }
            }
            out
        }
        BlockKind::Table { .. } => String::new(),
        BlockKind::CodeBlock { text, .. } => text.clone(),
        BlockKind::Quote { blocks } => blocks.iter().map(block_chars).collect(),
        BlockKind::Rule => String::new(),
        BlockKind::Image { alt, .. } => alt.clone(),
        BlockKind::Unknown { raw, .. } => raw.clone(),
    }
}

fn annotation_chars(annotations: &Annotations) -> String {
    let mut out = String::new();
    for key in [ANNOTATION_SOURCE_SYNTAX, "table_delimiter"] {
        if let Some(AnnotationValue::Str(text)) = annotations.get(key) {
            out.push_str(text);
        }
    }
    out
}

fn event_chars(event: &IrEvent) -> String {
    match event {
        IrEvent::Block(block) => block_chars(block),
        IrEvent::TableChunk(table) => {
            let mut out = String::new();
            for cell in &table.header {
                out.push_str(&spans_chars(std::slice::from_ref(cell)));
            }
            if let Some(AnnotationValue::Str(syntax)) =
                table.annotations.get(ANNOTATION_SOURCE_SYNTAX)
            {
                out.push_str(syntax);
            }
            for row in &table.rows {
                for cell in row {
                    out.push_str(&spans_chars(std::slice::from_ref(cell)));
                }
            }
            out.push_str(&annotation_chars(&table.annotations));
            out
        }
    }
}

/// Delimiter characters of detected tables are carried by compact metadata
/// (`table_delimiter`), not repeated per row, so they are not part of the
/// character-by-character cell preservation check.
fn expected_chars(text: &str, output: &[IrEvent]) -> String {
    let delimiters: Vec<char> = output
        .iter()
        .filter_map(|event| match event {
            IrEvent::TableChunk(table) => match table.annotations.get("table_delimiter") {
                Some(AnnotationValue::Str(value)) => value.chars().next(),
                _ => None,
            },
            _ => None,
        })
        .collect();
    text.chars()
        .filter(|ch| !ch.is_whitespace() && !delimiters.contains(ch))
        .collect()
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut rest = haystack.chars();
    for wanted in needle.chars() {
        if !rest.any(|character| character == wanted) {
            return false;
        }
    }
    true
}

#[test]
fn off_passthrough_preserves_errors_and_order() {
    let events = vec![
        Ok(raw("Title")),
        Err(DecodeError::Protocol("boom".into())),
        Ok(chunk(0, &["a", "b"])),
    ];
    let mut analyzed = analyze(
        Box::new(events.into_iter()),
        &DetectCfg {
            mode: DetectMode::Off,
            ..Default::default()
        },
    );
    assert_eq!(
        analyzed.next().expect("first event").expect("ok"),
        raw("Title")
    );
    assert!(matches!(
        analyzed.next().expect("error event"),
        Err(DecodeError::Protocol(_))
    ));
    assert_eq!(
        analyzed.next().expect("third event").expect("ok"),
        chunk(0, &["a", "b"])
    );
    assert!(analyzed.next().is_none());
}

#[test]
fn auto_leaves_native_blocks_and_table_chunks_untouched() {
    let input = stream(vec![native("plain."), chunk(0, &["a"]), raw("plain.")]);
    let output = collected(input, DetectMode::Auto);
    assert_eq!(output[0], native("plain."));
    assert_eq!(output[1], chunk(0, &["a"]));
    assert_eq!(output[2], raw("plain."));
}

#[test]
fn force_analyzes_native_and_skips_detected_blocks() {
    let output = collected(stream(vec![native("Introduction")]), DetectMode::Force);
    assert!(matches!(
        &output[0],
        IrEvent::Block(Block {
            kind: BlockKind::Heading { .. },
            source: SourceKind::Detected,
            ..
        })
    ));

    let detected = Block::new(
        BlockKind::Paragraph {
            spans: vec![Span::Text("tail".into())],
        },
        SourceKind::Detected,
    );
    let output = collected(
        stream(vec![IrEvent::Block(detected.clone())]),
        DetectMode::Force,
    );
    assert_eq!(output[0], IrEvent::Block(detected));
}

#[test]
fn priority_is_table_then_list_then_heading() {
    let table = collected(stream(vec![raw("a|b|c\n1|2|3\n4|5|6")]), DetectMode::Auto);
    assert!(matches!(&table[0], IrEvent::TableChunk(_)));

    let list = collected(stream(vec![raw("1. First\n2. Second")]), DetectMode::Auto);
    assert!(matches!(
        &list[0],
        IrEvent::Block(Block {
            kind: BlockKind::List { .. },
            ..
        })
    ));

    let heading = collected(stream(vec![raw("1. Section")]), DetectMode::Auto);
    assert!(matches!(
        &heading[0],
        IrEvent::Block(Block {
            kind: BlockKind::Heading { level: 1, .. },
            ..
        })
    ));

    let paragraph = collected(stream(vec![raw("| a | b |")]), DetectMode::Auto);
    assert_eq!(paragraph[0], raw("| a | b |"));
}

#[test]
fn one_raw_paragraph_splits_into_table_and_remainder_without_loss() {
    let text = "Name | Age | City\n--- | --- | ---\nAlice | 30 | NY\nBob | 25 | LA\nextra tail";
    let output = collected(stream(vec![raw(text)]), DetectMode::Auto);
    assert_eq!(output.len(), 2);
    assert!(matches!(&output[0], IrEvent::TableChunk(_)));
    match &output[1] {
        IrEvent::Block(Block {
            kind: BlockKind::Paragraph { spans },
            source: SourceKind::Detected,
            ..
        }) => assert_eq!(spans_chars(spans), "extra tail"),
        other => panic!("expected remainder paragraph, got {other:?}"),
    }
    let haystack: String = output.iter().map(event_chars).collect();
    let needle = expected_chars(text, &output);
    assert!(
        is_subsequence(&needle, &haystack),
        "needle={needle} haystack={haystack}"
    );
}

#[test]
fn outer_pipe_table_through_analyze_has_no_extra_columns() {
    let text = "| a | b |\n| --- | :---: |\n| 1 | 2 |\n| 3 | 4 |\ntail";
    let output = collected(stream(vec![raw(text)]), DetectMode::Auto);
    assert_eq!(output.len(), 2);
    match &output[0] {
        IrEvent::TableChunk(chunk) => {
            assert_eq!(
                chunk
                    .header
                    .iter()
                    .map(|span| spans_chars(std::slice::from_ref(span)))
                    .collect::<Vec<_>>(),
                vec!["a", "b"]
            );
            assert_eq!(chunk.align, vec![Align::None, Align::Center]);
            assert_eq!(chunk.rows.len(), 2);
            assert_eq!(
                chunk.rows[0]
                    .iter()
                    .map(|span| spans_chars(std::slice::from_ref(span)))
                    .collect::<Vec<_>>(),
                vec!["1", "2"]
            );
            assert_eq!(
                chunk.annotations.get("table_outer_pipes"),
                Some(&AnnotationValue::Bool(true))
            );
            assert!(!chunk.annotations.contains_key("original_table_lines"));
        }
        other => panic!("expected table chunk, got {other:?}"),
    }
    let mut validator = TableChunkValidator::new();
    for event in &output {
        validator.validate(event).expect("valid chunk protocol");
    }
    validator.finish().expect("table closed");
    let haystack: String = output.iter().map(event_chars).collect();
    let needle = expected_chars(text, &output);
    assert!(
        is_subsequence(&needle, &haystack),
        "needle={needle} haystack={haystack}"
    );
}

#[test]
fn unknown_and_unrecognized_paragraphs_pass_through() {
    let unknown = IrEvent::Block(Block::new(
        BlockKind::Unknown {
            raw: "???".into(),
            hint: None,
        },
        SourceKind::Raw,
    ));
    let paragraph = raw("Some sentence.");
    let output = collected(
        stream(vec![unknown.clone(), paragraph.clone()]),
        DetectMode::Auto,
    );
    assert_eq!(output[0], unknown);
    assert_eq!(output[1], paragraph);
}

struct CountingStream {
    events: std::vec::IntoIter<IrEvent>,
    pulled: Arc<AtomicUsize>,
}

impl Iterator for CountingStream {
    type Item = Result<IrEvent, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.pulled.fetch_add(1, Ordering::Relaxed);
        self.events.next().map(Ok)
    }
}

#[test]
fn analyze_is_lazy_on_long_streams() {
    let events: Vec<IrEvent> = (0..100).map(|_| raw("Introduction")).collect();
    let pulled = Arc::new(AtomicUsize::new(0));
    let mut analyzed = analyze(
        Box::new(CountingStream {
            events: events.into_iter(),
            pulled: Arc::clone(&pulled),
        }),
        &DetectCfg::default(),
    );
    assert!(analyzed.next().is_some());
    assert_eq!(pulled.load(Ordering::Relaxed), 1);
    for _ in 0..99 {
        assert!(analyzed.next().is_some());
    }
    assert_eq!(pulled.load(Ordering::Relaxed), 100);
}

#[test]
fn detected_tables_keep_the_global_chunk_protocol() {
    let input = stream(vec![chunk(0, &["a"]), raw("x|y|z\n1|2|3\n4|5|6")]);
    let output = collected(input, DetectMode::Auto);
    let mut validator = TableChunkValidator::new();
    for event in &output {
        validator.validate(event).expect("validated chunk protocol");
    }
    validator.finish().expect("table closed");
    let detected = output
        .iter()
        .filter_map(|event| match event {
            IrEvent::TableChunk(table) if table.source == SourceKind::Detected => {
                Some(table.table_id)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(detected, vec![1]);
}

#[test]
fn blank_line_separates_two_detected_tables() {
    let first = "Name | Age | City\n--- | --- | ---\nAlice | 30 | NY\nBob | 25 | LA";
    let second = "A; B; C\n1; 2; 3\n4; 5; 6";
    let output = collected(
        stream(vec![raw(first), raw(""), raw(second)]),
        DetectMode::Auto,
    );
    let ids = output
        .iter()
        .filter_map(|event| match event {
            IrEvent::TableChunk(chunk) if chunk.source == SourceKind::Detected => {
                Some((chunk.table_id, chunk.is_first, chunk.is_last))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, vec![(0, true, true), (1, true, true)]);
    let mut validator = TableChunkValidator::new();
    for event in &output {
        validator.validate(event).expect("valid chunk protocol");
    }
    validator.finish().expect("tables closed");
    let haystack: String = output.iter().map(event_chars).collect();
    let needle = expected_chars(&format!("{first}{second}"), &output);
    assert!(
        is_subsequence(&needle, &haystack),
        "needle={needle} haystack={haystack}"
    );
}

#[test]
fn heading_rules_through_analyze() {
    for (text, level) in [
        ("Introduction", 1),
        ("1. Section", 1),
        ("1.1. Sub", 2),
        ("1.2.3. Deep", 3),
        ("Глава 3", 1),
    ] {
        let output = collected(stream(vec![raw(text)]), DetectMode::Auto);
        assert_eq!(output.len(), 1, "{text}");
        match &output[0] {
            IrEvent::Block(Block {
                kind:
                    BlockKind::Heading {
                        level: actual,
                        spans,
                    },
                source: SourceKind::Detected,
                annotations,
            }) => {
                assert_eq!(*actual, level, "{text}");
                assert_eq!(spans_chars(spans), text);
                let confidence = match annotations.get(oryamd_core::ANNOTATION_CONFIDENCE) {
                    Some(AnnotationValue::Float(value)) => *value,
                    _ => 0.0,
                };
                assert!(confidence >= 0.8, "{text}: {confidence}");
                assert!(matches!(
                    annotations.get(oryamd_core::ANNOTATION_RULE),
                    Some(AnnotationValue::Str(_))
                ));
            }
            other => panic!("expected heading for {text}, got {other:?}"),
        }
    }
}

#[test]
fn underline_headings_keep_level_and_source_syntax() {
    for (text, syntax, level) in [("Title\n===", "===", 1), ("Title\n---", "---", 2)] {
        let output = collected(stream(vec![raw(text)]), DetectMode::Auto);
        assert_eq!(output.len(), 1, "{text}");
        match &output[0] {
            IrEvent::Block(Block {
                kind:
                    BlockKind::Heading {
                        level: actual,
                        spans,
                    },
                ..
            }) => {
                assert_eq!(*actual, level);
                assert_eq!(spans_chars(spans), "Title");
            }
            other => panic!("expected heading for {text}, got {other:?}"),
        }
        assert_eq!(
            event_chars(&output[0]),
            format!("Title{syntax}"),
            "underline markup must be preserved, not emitted as text"
        );
        let annotations = match &output[0] {
            IrEvent::Block(block) => &block.annotations,
            _ => unreachable!(),
        };
        assert_eq!(
            annotations.get(ANNOTATION_SOURCE_SYNTAX),
            Some(&AnnotationValue::Str(syntax.to_owned()))
        );
    }
}

#[test]
fn underline_heading_at_paragraph_start_keeps_the_remainder() {
    let text = "Title\n===\nbody line\nanother body line";
    let output = collected(stream(vec![raw(text)]), DetectMode::Auto);
    assert_eq!(output.len(), 2);
    match &output[0] {
        IrEvent::Block(Block {
            kind: BlockKind::Heading { spans, .. },
            ..
        }) => assert_eq!(spans_chars(spans), "Title"),
        other => panic!("expected heading, got {other:?}"),
    }
    match &output[1] {
        IrEvent::Block(Block {
            kind: BlockKind::Paragraph { spans },
            ..
        }) => assert_eq!(spans_chars(spans), "body line\nanother body line"),
        other => panic!("expected remainder paragraph, got {other:?}"),
    }
    let haystack: String = output.iter().map(event_chars).collect();
    let needle: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(
        is_subsequence(&needle, &haystack),
        "needle={needle} haystack={haystack}"
    );
}

#[test]
fn short_line_separated_by_blank_line_is_a_heading() {
    let output = collected(
        stream(vec![raw("Introduction"), raw("Some content.")]),
        DetectMode::Auto,
    );
    assert!(matches!(
        &output[0],
        IrEvent::Block(Block {
            kind: BlockKind::Heading { level: 1, .. },
            ..
        })
    ));
    assert_eq!(output[1], raw("Some content."));
}

#[test]
fn non_heading_candidates_stay_paragraphs_through_analyze() {
    for text in [
        "This is content\ncontinued here",
        "This is content.",
        "=== Section 2 ===",
    ] {
        let event = raw(text);
        let output = collected(stream(vec![event.clone()]), DetectMode::Auto);
        assert_eq!(output, vec![event], "{text}");
    }

    let long = "x".repeat(121);
    let event = raw(&long);
    let output = collected(stream(vec![event.clone()]), DetectMode::Auto);
    assert_eq!(output, vec![event]);
}

#[test]
fn list_and_table_lines_are_not_headings() {
    for text in ["• item", "1. First\n2. Second", "a|b|c\n1|2|3\n4|5|6"] {
        let output = collected(stream(vec![raw(text)]), DetectMode::Auto);
        assert!(
            !matches!(
                &output[0],
                IrEvent::Block(Block {
                    kind: BlockKind::Heading { .. },
                    ..
                })
            ),
            "{text} must not become a heading"
        );
    }
}

#[test]
fn list_markers_are_detected_with_annotations() {
    let output = collected(
        stream(vec![raw("- first\n  - nested\n- second")]),
        DetectMode::Auto,
    );
    assert_eq!(output.len(), 1);
    match &output[0] {
        IrEvent::Block(Block {
            kind:
                BlockKind::List {
                    ordered,
                    start,
                    items,
                },
            source: SourceKind::Detected,
            annotations,
        }) => {
            assert!(!ordered);
            assert_eq!(*start, 1);
            assert_eq!(items.len(), 3);
            assert_eq!(
                items.iter().map(|item| item.depth).collect::<Vec<_>>(),
                vec![0, 1, 0]
            );
            assert!(matches!(
                annotations.get(oryamd_core::ANNOTATION_CONFIDENCE),
                Some(AnnotationValue::Float(value)) if *value >= 0.8
            ));
            assert!(matches!(
                annotations.get(oryamd_core::ANNOTATION_RULE),
                Some(AnnotationValue::Str(value)) if value.starts_with("list_")
            ));
            assert!(matches!(
                annotations.get(ANNOTATION_ORIGINAL_MARKER),
                Some(AnnotationValue::List(values)) if values.len() == items.len()
            ));
        }
        other => panic!("expected detected list, got {other:?}"),
    }
}

#[test]
fn off_passthrough_and_force_mode_for_list_paragraphs() {
    let raw_list = raw("- item");
    let off = collected(stream(vec![raw_list.clone()]), DetectMode::Off);
    assert_eq!(off, vec![raw_list]);

    let native_list = native("- item");
    let auto = collected(stream(vec![native_list.clone()]), DetectMode::Auto);
    assert_eq!(auto, vec![native_list.clone()]);

    let force = collected(stream(vec![native_list]), DetectMode::Force);
    assert!(matches!(
        &force[0],
        IrEvent::Block(Block {
            kind: BlockKind::List { .. },
            source: SourceKind::Detected,
            ..
        })
    ));
}

#[test]
fn list_and_unmarked_tail_are_split_without_loss() {
    let text = "- first\nplain tail";
    let output = collected(stream(vec![raw(text)]), DetectMode::Auto);
    assert_eq!(output.len(), 2);
    assert!(matches!(
        &output[0],
        IrEvent::Block(Block {
            kind: BlockKind::List { .. },
            ..
        })
    ));
    match &output[1] {
        IrEvent::Block(Block {
            kind: BlockKind::Paragraph { spans },
            ..
        }) => assert_eq!(spans_chars(spans), "plain tail"),
        other => panic!("expected remainder paragraph, got {other:?}"),
    }
    let haystack: String = output.iter().map(event_chars).collect();
    let needle: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(
        is_subsequence(&needle, &haystack),
        "needle={needle} haystack={haystack}"
    );
}

#[test]
fn numbering_conflict_series_vs_single_heading() {
    let list = collected(stream(vec![raw("1. First\n2. Second")]), DetectMode::Auto);
    assert!(matches!(
        &list[0],
        IrEvent::Block(Block {
            kind: BlockKind::List { .. },
            ..
        })
    ));

    let heading = collected(stream(vec![raw("1. Section")]), DetectMode::Auto);
    assert!(matches!(
        &heading[0],
        IrEvent::Block(Block {
            kind: BlockKind::Heading { level: 1, .. },
            ..
        })
    ));

    for marker in ["1)", "а)", "I.", "§"] {
        let text = format!("{marker} only");
        let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
        assert!(
            matches!(
                &output[0],
                IrEvent::Block(Block {
                    kind: BlockKind::List { .. },
                    ..
                })
            ),
            "{marker}"
        );
    }
}

#[test]
fn list_detection_is_idempotent() {
    let input = vec![
        raw("- first\n  - nested"),
        raw("1. One\n2. Two"),
        raw("- [x] done"),
    ];
    let first = collected(stream(input), DetectMode::Auto);
    let second = collected(stream(first.clone()), DetectMode::Auto);
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
}

#[test]
fn heading_detection_respects_off_mode_and_is_idempotent() {
    let input = vec![
        raw("Title\n===\nbody"),
        raw("Introduction"),
        raw("1. Section"),
    ];
    let off = collected(stream(input.clone()), DetectMode::Off);
    assert_eq!(off, input);

    let first = collected(stream(input), DetectMode::Auto);
    let second = collected(stream(first.clone()), DetectMode::Auto);
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
}

proptest! {
    #[test]
    fn preserves_non_whitespace_characters(chars in prop::collection::vec(
        prop_oneof![
            Just(' '), Just('\n'), Just('|'), Just('-'), Just('='), Just('.'),
            Just('1'), Just('2'), Just('🎉'), Just('😀'), Just('\\'), Just('<'),
            Just('>'), Just('&'), prop::char::range('a', 'z'),
        ],
        1..80,
    )) {
        let text: String = chars.into_iter().collect();
        let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
        let haystack: String = output.iter().map(event_chars).collect();
        let needle = expected_chars(&text, &output);
        prop_assert!(
            is_subsequence(&needle, &haystack),
            "needle={needle} haystack={haystack}"
        );
    }

    #[test]
    fn list_markup_preserves_non_whitespace_characters(chars in prop::collection::vec(
        prop_oneof![
            Just('•'), Just('—'), Just('▪'), Just('·'), Just('-'), Just('*'),
            Just('['), Just(']'), Just('x'), Just('X'),
            Just(' '), Just('\t'), Just('\n'),
            Just('1'), Just('2'), Just('а'), Just('б'), Just('I'), Just('§'),
            Just('.'), Just(')'), Just('🎉'), Just('😀'), Just('\\'), Just('<'),
            Just('>'), Just('&'), prop::char::range('a', 'z'),
        ],
        1..60,
    )) {
        let text: String = chars.into_iter().collect();
        let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
        let haystack: String = output.iter().map(event_chars).collect();
        let needle = expected_chars(&text, &output);
        prop_assert!(
            is_subsequence(&needle, &haystack),
            "needle={needle} haystack={haystack}"
        );
    }

    #[test]
    fn table_markup_preserves_non_whitespace_characters(chars in prop::collection::vec(
        prop_oneof![
            Just('|'), Just('\\'), Just('-'), Just(':'), Just(';'), Just('\t'),
            Just(' '), Just('\n'), Just('1'), Just('2'), Just('а'), Just('б'),
            Just('🎉'), Just('😀'), Just('<'), Just('>'), Just('&'),
            prop::char::range('a', 'z'),
        ],
        1..80,
    )) {
        let body: String = chars.into_iter().collect();
        let text = format!("h1|h2|h3\n{body}\n1|2|3\n4|5|6");
        let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
        let haystack: String = output.iter().map(event_chars).collect();
        let needle = expected_chars(&text, &output);
        prop_assert!(
            is_subsequence(&needle, &haystack),
            "needle={needle} haystack={haystack}"
        );
    }

    #[test]
    fn analyze_is_idempotent(chars in prop::collection::vec(
        prop_oneof![
            Just(' '), Just('\n'), Just('|'), Just('-'), Just('='), Just('.'),
            Just('1'), Just('2'), Just('🎉'), Just('😀'), Just('\\'), Just('<'),
            Just('>'), Just('&'), prop::char::range('a', 'z'),
        ],
        1..80,
    )) {
        let text: String = chars.into_iter().collect();
        let first = collected(stream(vec![raw(&text)]), DetectMode::Auto);
        let second = collected(stream(first.clone()), DetectMode::Auto);
        prop_assert_eq!(format!("{first:?}"), format!("{second:?}"));
    }
}

fn assert_idempotent(events: &[IrEvent]) {
    let second = collected(stream(events.to_vec()), DetectMode::Auto);
    assert_eq!(format!("{events:?}"), format!("{second:?}"));
}

fn assert_preserves_chars(text: &str, output: &[IrEvent]) {
    let haystack: String = output.iter().map(event_chars).collect();
    let needle = expected_chars(text, output);
    assert!(
        is_subsequence(&needle, &haystack),
        "needle={needle} haystack={haystack}"
    );
}

fn assert_valid_chunks(output: &[IrEvent]) {
    let mut validator = TableChunkValidator::new();
    for event in output {
        validator.validate(event).expect("valid chunk protocol");
    }
    validator.finish().expect("table closed");
}

fn chunks_of(output: &[IrEvent]) -> Vec<&TableChunk> {
    output
        .iter()
        .filter_map(|event| match event {
            IrEvent::TableChunk(chunk) => Some(chunk),
            IrEvent::Block(_) => None,
        })
        .collect()
}

#[test]
fn long_table_in_one_paragraph_is_a_single_table() {
    let mut lines = vec!["| Name | Value |".to_owned(), "| --- | ---: |".to_owned()];
    for index in 0..20 {
        lines.push(format!("| row{index} | {index} |"));
    }
    let text = lines.join("\n");
    let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
    assert!(
        output
            .iter()
            .all(|event| matches!(event, IrEvent::TableChunk(_))),
        "no remainder paragraphs for a long table"
    );
    let chunks = chunks_of(&output);
    assert_eq!(
        chunks.iter().map(|chunk| chunk.rows.len()).sum::<usize>(),
        20
    );
    assert_eq!(chunks.iter().filter(|chunk| chunk.is_first).count(), 1);
    assert_eq!(chunks.iter().filter(|chunk| chunk.is_last).count(), 1);
    for chunk in &chunks {
        assert_eq!(chunk.header.len(), 2);
        assert_eq!(chunk.align, vec![Align::None, Align::Right]);
        assert_eq!(chunk.annotations, chunks[0].annotations);
    }
    assert_valid_chunks(&output);
    assert_preserves_chars(&text, &output);
    assert_idempotent(&output);
}

#[test]
fn table_after_window_boundary_in_one_paragraph() {
    let mut lines: Vec<String> = (0..9)
        .map(|index| format!("Sentence number {index}."))
        .collect();
    lines.push("| Name | Value |".to_owned());
    lines.push("| --- | --- |".to_owned());
    for index in 0..10 {
        lines.push(format!("| r{index} | {index} |"));
    }
    let text = lines.join("\n");
    let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
    assert_valid_chunks(&output);
    let chunks = chunks_of(&output);
    assert_eq!(
        chunks.iter().map(|chunk| chunk.rows.len()).sum::<usize>(),
        10
    );
    assert_eq!(chunks.iter().filter(|chunk| chunk.is_first).count(), 1);
    assert_eq!(chunks.iter().filter(|chunk| chunk.is_last).count(), 1);

    let prose: String = output
        .iter()
        .filter_map(|event| match event {
            IrEvent::Block(Block {
                kind: BlockKind::Paragraph { spans },
                source: SourceKind::Raw | SourceKind::Detected,
                ..
            }) => Some(spans_chars(spans)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .concat();
    let expected_prose: String = lines[..9].join("\n");
    assert_eq!(prose.trim_end_matches('\n'), expected_prose);
    assert_preserves_chars(&text, &output);
    assert_idempotent(&output);
}

#[test]
fn table_then_list_then_heading_in_one_paragraph() {
    let mut lines = vec!["| Name | Value |".to_owned(), "| --- | ---: |".to_owned()];
    for index in 0..10 {
        lines.push(format!("| r{index} | {index} |"));
    }
    for index in 0..10 {
        lines.push(format!("- bullet {index}"));
    }
    lines.push("1. Conclusion".to_owned());
    let text = lines.join("\n");
    let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
    assert_valid_chunks(&output);

    let first_list = output
        .iter()
        .position(|event| {
            matches!(
                event,
                IrEvent::Block(Block {
                    kind: BlockKind::List { .. },
                    ..
                })
            )
        })
        .expect("list after table");
    assert!(first_list > 0);
    assert!(output[..first_list]
        .iter()
        .all(|event| matches!(event, IrEvent::TableChunk(_))));
    assert_eq!(
        chunks_of(&output[..first_list])
            .iter()
            .map(|c| c.rows.len())
            .sum::<usize>(),
        10
    );

    let items = match &output[first_list] {
        IrEvent::Block(Block {
            kind: BlockKind::List { items, .. },
            source: SourceKind::Detected,
            ..
        }) => items,
        other => panic!("expected list, got {other:?}"),
    };
    assert_eq!(items.len(), 10);
    assert!(items.iter().all(|item| item.depth == 0));

    assert_eq!(output.len(), first_list + 2, "exactly one trailing heading");
    match &output[first_list + 1] {
        IrEvent::Block(Block {
            kind: BlockKind::Heading { level: 1, spans },
            source: SourceKind::Detected,
            ..
        }) => assert_eq!(spans_chars(spans), "1. Conclusion"),
        other => panic!("expected heading, got {other:?}"),
    }
    assert_preserves_chars(&text, &output);
    assert_idempotent(&output);
}

#[test]
fn list_longer_than_window_is_a_single_list() {
    let lines: Vec<String> = (0..12)
        .map(|index| {
            if index % 2 == 0 {
                format!("- item {index}")
            } else {
                format!("  - item {index}")
            }
        })
        .collect();
    let text = lines.join("\n");
    let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
    assert_eq!(output.len(), 1);
    let items = match &output[0] {
        IrEvent::Block(Block {
            kind: BlockKind::List { items, .. },
            source: SourceKind::Detected,
            annotations,
        }) => {
            assert!(matches!(
                annotations.get(ANNOTATION_ORIGINAL_MARKER),
                Some(AnnotationValue::List(values)) if values.len() == 12
            ));
            items
        }
        other => panic!("expected one list, got {other:?}"),
    };
    assert_eq!(items.len(), 12);
    assert_eq!(
        items.iter().map(|item| item.depth).collect::<Vec<_>>(),
        (0..12)
            .map(|index| u8::from(index % 2 != 0))
            .collect::<Vec<_>>()
    );
    assert_preserves_chars(&text, &output);
    assert_idempotent(&output);
}

#[test]
fn table_and_trailing_prose_emit_bounded_paragraphs() {
    let mut lines = vec!["| Name | Value |".to_owned(), "| --- | --- |".to_owned()];
    for index in 0..10 {
        lines.push(format!("| r{index} | {index} |"));
    }
    let prose: Vec<String> = (0..20)
        .map(|index| format!("Trailing prose line number {index}."))
        .collect();
    lines.extend(prose.iter().cloned());
    let text = lines.join("\n");
    let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
    assert_valid_chunks(&output);
    assert_eq!(
        chunks_of(&output)
            .iter()
            .map(|c| c.rows.len())
            .sum::<usize>(),
        10
    );

    let mut paragraphs = Vec::new();
    for event in &output {
        if let IrEvent::Block(block) = event {
            assert_eq!(block.source, SourceKind::Detected);
            assert_eq!(
                block.annotations.get(ANNOTATION_RULE),
                Some(&AnnotationValue::Str("remainder".into()))
            );
            let BlockKind::Paragraph { spans } = &block.kind else {
                panic!("expected remainder paragraph, got {:?}", block.kind);
            };
            paragraphs.push(spans_chars(spans));
        }
    }
    assert!(!paragraphs.is_empty());
    assert_eq!(paragraphs.concat().trim_end_matches('\n'), prose.join("\n"));
    assert_preserves_chars(&text, &output);
    assert_idempotent(&output);
}

fn arb_line() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("alpha beta gamma".to_owned()),
        Just("row1|row2|row3".to_owned()),
        Just("| --- | --- | --- |".to_owned()),
        Just("- bullet item".to_owned()),
        Just("  - nested item".to_owned()),
        Just("    - shifted item".to_owned()),
        Just("-\t[x] shifted task".to_owned()),
        Just("ё) localized item".to_owned()),
        Just("1. Numbered".to_owned()),
        Just("Title".to_owned()),
        Just("===".to_owned()),
        Just("plain sentence.".to_owned()),
        "[a-z0-9|\\- ]{1,12}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn long_paragraphs_preserve_characters(lines in prop::collection::vec(arb_line(), 1..40)) {
        let text = lines.join("\n");
        let output = collected(stream(vec![raw(&text)]), DetectMode::Auto);
        let haystack: String = output.iter().map(event_chars).collect();
        let needle = expected_chars(&text, &output);
        prop_assert!(
            is_subsequence(&needle, &haystack),
            "needle={needle} haystack={haystack}"
        );
    }

    #[test]
    fn long_paragraphs_are_idempotent(lines in prop::collection::vec(arb_line(), 1..40)) {
        let text = lines.join("\n");
        let first = collected(stream(vec![raw(&text)]), DetectMode::Auto);
        let second = collected(stream(first.clone()), DetectMode::Auto);
        prop_assert_eq!(format!("{first:?}"), format!("{second:?}"));
    }
}

fn complete_pipe_profile() -> std::sync::Arc<oryamd_core::DocProfile> {
    use oryamd_core::{ByteSource, DecodeCfg, DocProfile, FileFormat};

    let text = b"a|b|c\nd|e|f\ng|h|i\n".to_vec();
    let profile = DocProfile::scan(
        &mut ByteSource::from_cursor(text),
        FileFormat::Txt,
        &DecodeCfg::default(),
    )
    .expect("profile scan");
    assert!(profile.complete);
    assert_eq!(profile.delimiter.consistency, 1.0);
    std::sync::Arc::new(profile)
}

fn has_table(events: &[IrEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, IrEvent::TableChunk(_)))
}

#[test]
fn cascade_runs_tier0_tier1_and_exits_before_tier2_on_text() {
    let (stream, counters) = oryamd_detect::analyze_with_stats(
        stream(vec![raw(
            "Name|Age|City\n---|---|---\nAlice|30|NY\nBob|25|LA",
        )]),
        &DetectCfg::default(),
    );
    let output: Vec<IrEvent> = stream.map(|event| event.expect("ok")).collect();
    let stats = counters.snapshot();
    assert!(has_table(&output));
    assert!(stats.tier0 > 0);
    assert!(stats.tier1 > 0);
    assert_eq!(stats.tier2, 0, "txt/csv/html carry no coordinates");
    assert!(stats.early_exit > 0, "confident table exits early");
    assert!(stats.incomplete > 0, "no profile -> online/local evidence");
    for event in &output {
        match event {
            IrEvent::TableChunk(chunk) => {
                let evidence = oryamd_core::Evidence::from_annotations(&chunk.annotations)
                    .expect("versioned evidence");
                assert_eq!(evidence.tier(), 1);
                assert!(evidence.is_incomplete());
            }
            IrEvent::Block(block) => {
                assert!(
                    oryamd_core::Evidence::from_annotations(&block.annotations).is_some(),
                    "every detected block has versioned evidence"
                );
            }
        }
    }
}

#[test]
fn table_sensitivity_accepts_or_rejects_the_same_disputed_case() {
    let three_rows = raw("Name|Age|City\nAlice|30|NY\nBob|25|LA");
    let profile = Some(complete_pipe_profile());
    for (sensitivity, accepted) in [
        (oryamd_core::TableSensitivity::Low, false),
        (oryamd_core::TableSensitivity::Normal, true),
        (oryamd_core::TableSensitivity::High, true),
    ] {
        let cfg = DetectCfg {
            profile: profile.clone(),
            table_sensitivity: sensitivity,
            ..DetectCfg::default()
        };
        let events: Vec<IrEvent> = analyze(stream(vec![three_rows.clone()]), &cfg)
            .map(|event| event.expect("ok"))
            .collect();
        assert_eq!(has_table(&events), accepted, "sensitivity {sensitivity:?}");
    }

    let two_rows = raw("Name|Age|City\nAlice|30|NY");
    for (sensitivity, accepted) in [
        (oryamd_core::TableSensitivity::Low, false),
        (oryamd_core::TableSensitivity::Normal, false),
        (oryamd_core::TableSensitivity::High, true),
    ] {
        let cfg = DetectCfg {
            table_sensitivity: sensitivity,
            ..DetectCfg::default()
        };
        let events: Vec<IrEvent> = analyze(stream(vec![two_rows.clone()]), &cfg)
            .map(|event| event.expect("ok"))
            .collect();
        assert_eq!(has_table(&events), accepted, "two-row {sensitivity:?}");
    }
}

#[test]
fn complete_and_incomplete_profiles_produce_distinct_evidence() {
    let mut partial = (*complete_pipe_profile()).clone();
    partial.complete = false;
    let input = raw("Name|Age|City\nAlice|30|NY\nBob|25|LA");
    let mut results = Vec::new();
    for profile in [
        Some(complete_pipe_profile()),
        Some(std::sync::Arc::new(partial)),
        None,
    ] {
        let cfg = DetectCfg {
            profile,
            ..DetectCfg::default()
        };
        let events: Vec<IrEvent> = analyze(stream(vec![input.clone()]), &cfg)
            .map(|event| event.expect("ok"))
            .collect();
        let evidence = events
            .iter()
            .find_map(|event| match event {
                IrEvent::TableChunk(chunk) => {
                    oryamd_core::Evidence::from_annotations(&chunk.annotations)
                }
                _ => None,
            })
            .expect("table evidence");
        results.push((evidence.is_incomplete(), evidence.stats.clone()));
    }
    assert!(!results[0].0, "complete profile");
    assert!(results[0].1.contains_key("profile_consistency"));
    assert!(results[1].0, "incomplete profile");
    assert!(!results[1].1.contains_key("profile_consistency"));
    assert!(results[2].0, "missing profile uses local windows");
    assert_eq!(results[1].1, results[2].1);
}

#[test]
fn cascade_output_and_counters_are_deterministic() {
    let cfg = DetectCfg {
        profile: Some(complete_pipe_profile()),
        ..DetectCfg::default()
    };
    let input = || stream(vec![raw("Name|Age|City\nAlice|30|NY\nBob|25|LA\n- item")]);
    let (first, first_counters) = oryamd_detect::analyze_with_stats(input(), &cfg);
    let (second, second_counters) = oryamd_detect::analyze_with_stats(input(), &cfg);
    let first: Vec<IrEvent> = first.map(|event| event.expect("ok")).collect();
    let second: Vec<IrEvent> = second.map(|event| event.expect("ok")).collect();
    assert_eq!(first, second);
    assert_eq!(first_counters.snapshot(), second_counters.snapshot());
}
