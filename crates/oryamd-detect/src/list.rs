//! Internal bullet and numbered list detector (tier 0/1, MVP scope).
//!
//! A marker is recognised only at the beginning of a line, after leading
//! spaces or tabs. Bullets are `• — - * ▪ ·`; ordered markers are `N.`, `N)`,
//! Cyrillic `а)`–`я)`, `ё)`, `А)`–`Я)`, `Ё)`, Latin `a)`–`z)` and `A)`–`Z)`,
//! Roman `I.` and `§`. The `N.` form is ambiguous with a heading (§5.1), so it
//! becomes a list only in a run of at least two consecutive numbered lines;
//! every other ordered form forms a list even from one item.
//!
//! Nesting is taken from the leading indent (a tab counts as four spaces) and
//! normalised relative to the smallest indent of the current list run by the
//! median gap between distinct indents, so the top level is always `depth = 0`
//! even when the whole list is shifted right. Normalisation is deferred until
//! the run ends, which keeps depths consistent across line windows.
//! `ListItem.depth` is zero-based and clamped to `0..=255`.
//! `[ ]`, `[x]` and `[X]` right after the marker set `task`; the exact marker
//! token, including the original spaces/tabs before the checkbox, is kept in
//! `original_marker`. Detected blocks are `SourceKind::Detected` with
//! deterministic `confidence` (0.88 for a run, 0.86 for a single bullet) and
//! `rule` annotations.
//!
//! MVP limitation: continuation lines are **not** glued to the previous item
//! (that is ALPHA E6-6). An unmarked line that shares the raw paragraph with a
//! list is emitted by the coordinator as a separate `Paragraph`, so no content
//! is lost. No `DocProfile` is used: all evidence is local to the current line
//! window, while a confirmed list may be extended across consecutive windows
//! by [`Session`].

use oryamd_core::{
    AnnotationValue, Annotations, Block, BlockKind, IrEvent, ListItem, SourceKind, Span,
    ANNOTATION_ORIGINAL_MARKER,
};

#[cfg(test)]
use crate::rules::{detection, Detection};
use crate::rules::{
    with_detection, LIST_CONFIDENCE, LIST_SINGLE_CONFIDENCE, RULE_LIST_BULLET, RULE_LIST_NUMBERED,
};

const BULLETS: [char; 6] = ['•', '—', '-', '*', '▪', '·'];
const ROMAN: &[u8] = b"IVXLCDM";

struct Marker {
    indent: usize,
    token: String,
    text: String,
    ordered: bool,
    needs_series: bool,
    start: u32,
    task: Option<bool>,
}

fn leading_indent(line: &str) -> (usize, usize) {
    let mut indent = 0usize;
    let mut offset = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => {
                indent += 1;
                offset += 1;
            }
            '\t' => {
                indent += 4;
                offset += 1;
            }
            _ => break,
        }
    }
    (indent, offset)
}

fn parse_marker(line: &str) -> Option<Marker> {
    let (indent, offset) = leading_indent(line);
    let rest = &line[offset..];
    let first = rest.chars().next()?;
    let bytes = rest.as_bytes();

    let (mut token, ordered, needs_series, start, tail) = if BULLETS.contains(&first) {
        let tail = &rest[first.len_utf8()..];
        (first.to_string(), false, false, 1, tail)
    } else if first.is_ascii_digit() {
        let mut end = 0usize;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let digits = &rest[..end];
        let after = &rest[end..];
        if let Some(tail) = after.strip_prefix('.') {
            (
                format!("{digits}."),
                true,
                true,
                digits.parse::<u32>().unwrap_or(1),
                tail,
            )
        } else {
            let tail = after.strip_prefix(')')?;
            (
                format!("{digits})"),
                true,
                false,
                digits.parse::<u32>().unwrap_or(1),
                tail,
            )
        }
    } else if rest[first.len_utf8()..].starts_with(')')
        && (('а'..='я').contains(&first)
            || ('А'..='Я').contains(&first)
            || matches!(first, 'ё' | 'Ё')
            || first.is_ascii_alphabetic())
    {
        (
            format!("{first})"),
            true,
            false,
            1,
            &rest[first.len_utf8() + 1..],
        )
    } else if first.is_ascii_uppercase() && ROMAN.contains(&(first as u8)) {
        let mut end = 1usize;
        while end < bytes.len() && ROMAN.contains(&bytes[end]) {
            end += 1;
        }
        let tail = rest[end..].strip_prefix('.')?;
        (format!("{}.", &rest[..end]), true, false, 1, tail)
    } else if first == '§' {
        ("§".to_owned(), true, false, 1, &rest[first.len_utf8()..])
    } else {
        return None;
    };

    if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
        return None;
    }
    let mut text = tail.trim_start().to_owned();
    let separator = &tail[..tail.len() - text.len()];

    let checkbox = if let Some(after) = text.strip_prefix("[ ]") {
        Some((false, "[ ]", after))
    } else if let Some(after) = text.strip_prefix("[x]") {
        Some((true, "[x]", after))
    } else {
        text.strip_prefix("[X]").map(|after| (true, "[X]", after))
    };
    let task = checkbox.map(|(value, _, _)| value);
    if let Some((_, marker, after)) = checkbox {
        if !after.is_empty() && !after.starts_with(char::is_whitespace) {
            return None;
        }
        token.push_str(separator);
        token.push_str(marker);
        text = after.trim_start().to_owned();
    }

    Some(Marker {
        indent,
        token,
        text,
        ordered,
        needs_series,
        start,
        task,
    })
}

pub(crate) fn is_marker_line(line: &str) -> bool {
    parse_marker(line).is_some()
}

pub(crate) fn is_decimal_numbered_line(line: &str) -> bool {
    parse_marker(line).is_some_and(|marker| marker.needs_series && marker.token.ends_with('.'))
}

/// Streaming list session over one paragraph.
///
/// A list is a single atomic `Block`, so its items are accumulated only for the
/// current paragraph (bounded by `PARAGRAPH_MAX_BYTES`); the document is never
/// collected and the coordinator still looks at one bounded line window at a
/// time. Depth normalisation is deferred to [`Self::finish`] so that a list
/// longer than one window keeps consistent depths and one `original_marker`
/// annotation.
pub(crate) struct Session {
    ordered: bool,
    start: u32,
    raw: Vec<Marker>,
}

impl Session {
    pub(crate) fn start(lines: &[String]) -> Option<(Self, usize)> {
        let first = parse_marker(lines.first()?)?;
        let ordered = first.ordered;
        let mut raw = Vec::new();
        for line in lines {
            match parse_marker(line) {
                Some(marker) if marker.ordered == ordered => raw.push(marker),
                _ => break,
            }
        }
        if first.needs_series && raw.len() < 2 {
            return None;
        }
        let consumed = raw.len();
        Some((
            Self {
                ordered,
                start: first.start,
                raw,
            },
            consumed,
        ))
    }

    /// Continues the list while the next line starts with a marker of the same
    /// ordered/unordered family; returns `false` at a real boundary.
    pub(crate) fn push_line(&mut self, line: &str) -> bool {
        match parse_marker(line) {
            Some(marker) if marker.ordered == self.ordered => {
                self.raw.push(marker);
                true
            }
            _ => false,
        }
    }

    pub(crate) fn finish(self) -> IrEvent {
        let Self {
            ordered,
            start,
            raw,
        } = self;
        let mut indents: Vec<usize> = raw.iter().map(|marker| marker.indent).collect();
        indents.sort_unstable();
        indents.dedup();
        let mut steps: Vec<usize> = indents
            .windows(2)
            .map(|window| window[1] - window[0])
            .filter(|step| *step > 0)
            .collect();
        steps.sort_unstable();
        let base = indents.first().copied().unwrap_or(0);
        let step = if steps.is_empty() {
            4
        } else {
            steps[steps.len() / 2].max(1)
        };

        let items: Vec<ListItem> = raw
            .iter()
            .map(|marker| ListItem {
                depth: (marker.indent.saturating_sub(base) / step).min(255) as u8,
                task: marker.task,
                blocks: vec![Block::new(
                    BlockKind::Paragraph {
                        spans: vec![Span::Text(marker.text.clone())],
                    },
                    SourceKind::Detected,
                )],
            })
            .collect();

        let mut annotations = Annotations::new();
        let (confidence, rule) = if ordered {
            (LIST_CONFIDENCE, RULE_LIST_NUMBERED)
        } else {
            (
                if items.len() == 1 {
                    LIST_SINGLE_CONFIDENCE
                } else {
                    LIST_CONFIDENCE
                },
                RULE_LIST_BULLET,
            )
        };
        with_detection(&mut annotations, confidence, rule);
        annotations.insert(
            ANNOTATION_ORIGINAL_MARKER.to_owned(),
            AnnotationValue::List(
                raw.iter()
                    .map(|marker| AnnotationValue::Str(marker.token.clone()))
                    .collect(),
            ),
        );

        IrEvent::Block(Block::with_annotations(
            BlockKind::List {
                ordered,
                start,
                items,
            },
            SourceKind::Detected,
            annotations,
        ))
    }
}

#[cfg(test)]
pub(crate) fn detect(lines: &[String]) -> Option<Detection> {
    let (session, consumed) = Session::start(lines)?;
    Some(detection(vec![session.finish()], consumed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> String {
        text.to_owned()
    }

    fn list_kind(event: &IrEvent) -> (bool, u32, &[ListItem]) {
        match event {
            IrEvent::Block(Block {
                kind:
                    BlockKind::List {
                        ordered,
                        start,
                        items,
                    },
                ..
            }) => (*ordered, *start, items),
            other => panic!("expected list, got {other:?}"),
        }
    }

    fn annotations(event: &IrEvent) -> &Annotations {
        match event {
            IrEvent::Block(block) => &block.annotations,
            other => panic!("expected block, got {other:?}"),
        }
    }

    fn confidence(event: &IrEvent) -> f64 {
        match annotations(event).get(oryamd_core::ANNOTATION_CONFIDENCE) {
            Some(AnnotationValue::Float(value)) => *value,
            _ => 0.0,
        }
    }

    fn rule(event: &IrEvent) -> Option<&str> {
        match annotations(event).get(oryamd_core::ANNOTATION_RULE) {
            Some(AnnotationValue::Str(value)) => Some(value.as_str()),
            _ => None,
        }
    }

    fn marker_tokens(event: &IrEvent) -> Vec<String> {
        let Some(AnnotationValue::List(values)) =
            annotations(event).get(ANNOTATION_ORIGINAL_MARKER)
        else {
            return Vec::new();
        };
        values
            .iter()
            .filter_map(|value| match value {
                AnnotationValue::Str(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn item_text(item: &ListItem) -> String {
        item.blocks
            .iter()
            .map(|block| match &block.kind {
                BlockKind::Paragraph { spans } => spans
                    .iter()
                    .map(|span| match span {
                        Span::Text(text) => text.as_str(),
                        _ => "",
                    })
                    .collect::<String>(),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn every_bullet_marker_is_detected() {
        for marker in BULLETS {
            let found = detect(&[line(&format!("{marker} item"))]).expect("bullet list");
            let (ordered, _, items) = list_kind(&found.events[0]);
            assert!(!ordered);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].depth, 0);
            assert_eq!(found.consumed, 1);
        }
    }

    #[test]
    fn ordered_markers_and_checkboxes() {
        let found = detect(&[line("1) first"), line("2) second")]).expect("numbered list");
        let (ordered, start, items) = list_kind(&found.events[0]);
        assert!(ordered);
        assert_eq!(start, 1);
        assert_eq!(items.len(), 2);

        for (marker, task) in [
            ("[ ]", Some(false)),
            ("[x]", Some(true)),
            ("[X]", Some(true)),
        ] {
            let task_found = detect(&[line(&format!("- {marker} done"))]).expect("task list");
            let (_, _, items) = list_kind(&task_found.events[0]);
            assert_eq!(items[0].task, task);
        }
        let checkbox = detect(&[line("- [x] done")]).expect("task list");
        let markers = match &checkbox.events[0] {
            IrEvent::Block(block) => block.annotations.get(ANNOTATION_ORIGINAL_MARKER),
            _ => None,
        };
        assert!(matches!(
            markers,
            Some(AnnotationValue::List(values)) if values.len() == 1
        ));
    }

    #[test]
    fn single_numbered_dot_is_not_a_list() {
        assert!(detect(&[line("1. Section")]).is_none());
        assert!(detect(&[line("а) only")]).is_some());
        assert!(detect(&[line("I. only")]).is_some());
        assert!(detect(&[line("§ only")]).is_some());
    }

    #[test]
    fn numbered_series_and_nesting() {
        let found = detect(&[
            line("1. First"),
            line("  1. Inner"),
            line("    1. Deeper"),
            line("2. Second"),
        ])
        .expect("nested list");
        let (ordered, _, items) = list_kind(&found.events[0]);
        assert!(ordered);
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].depth, 0);
        assert!(items[1].depth > items[0].depth);
        assert!(items[2].depth > items[1].depth);
        assert_eq!(found.consumed, 4);

        let with_tabs = detect(&[line("- a"), line("\t- b")]).expect("tab list");
        let (_, _, items) = list_kind(&with_tabs.events[0]);
        assert!(items[1].depth > items[0].depth);
    }

    #[test]
    fn marker_line_detection_matches_parse() {
        assert!(is_marker_line("• item"));
        assert!(is_marker_line("  - item"));
        assert!(is_marker_line("а) item"));
        assert!(is_marker_line("§ item"));
        assert!(!is_marker_line("plain text"));
        assert!(!is_marker_line("---"));
        assert!(!is_marker_line("-item"));
    }

    #[test]
    fn localized_ordered_markers_form_single_item_lists() {
        for marker in [
            "а)", "б)", "я)", "А)", "Я)", "a)", "z)", "A)", "Z)", "I.", "§",
        ] {
            let found = detect(&[line(&format!("{marker} item"))])
                .unwrap_or_else(|| panic!("marker {marker} must be recognized"));
            let (ordered, start, items) = list_kind(&found.events[0]);
            assert!(ordered, "{marker}");
            assert_eq!(start, 1, "{marker}");
            assert_eq!(items.len(), 1, "{marker}");
            assert_eq!(item_text(&items[0]), "item");
            assert_eq!(marker_tokens(&found.events[0]), vec![marker], "{marker}");
            assert_eq!(rule(&found.events[0]), Some(RULE_LIST_NUMBERED));
        }
    }

    #[test]
    fn checkbox_markers_are_preserved_verbatim() {
        for (checkbox, task) in [
            ("[ ]", Some(false)),
            ("[x]", Some(true)),
            ("[X]", Some(true)),
        ] {
            let found = detect(&[line(&format!("- {checkbox} done"))]).expect("task list");
            let (_, _, items) = list_kind(&found.events[0]);
            assert_eq!(items[0].task, task, "{checkbox}");
            assert_eq!(item_text(&items[0]), "done");
            assert_eq!(
                marker_tokens(&found.events[0]),
                vec![format!("- {checkbox}")]
            );
        }
    }

    #[test]
    fn single_bullet_is_a_list_but_empty_runs_are_not() {
        let found = detect(&[line("• item")]).expect("single bullet");
        let (ordered, _, items) = list_kind(&found.events[0]);
        assert!(!ordered);
        assert_eq!(items.len(), 1);
        assert_eq!(confidence(&found.events[0]), LIST_SINGLE_CONFIDENCE);
        assert_eq!(rule(&found.events[0]), Some(RULE_LIST_BULLET));

        assert!(detect(&[]).is_none());
        assert!(detect(&[line("")]).is_none());
        assert!(detect(&[line("plain text")]).is_none());
        assert!(detect(&[line("---")]).is_none());
        assert!(detect(&[line("=== Section 2 ===")]).is_none());
    }

    #[test]
    fn marker_requires_a_separator_or_end_of_line() {
        assert!(detect(&[line("-item")]).is_none());
        assert!(detect(&[line("1.item")]).is_none());
        assert!(detect(&[line("•item")]).is_none());
        let found = detect(&[line("-\titem")]).expect("tab separator");
        let (_, _, items) = list_kind(&found.events[0]);
        assert_eq!(item_text(&items[0]), "item");
    }

    #[test]
    fn unmarked_lines_are_not_consumed() {
        let found = detect(&[line("- first"), line("plain tail"), line("- second")])
            .expect("list must stop at the unmarked line");
        assert_eq!(found.consumed, 1);
        let (_, _, items) = list_kind(&found.events[0]);
        assert_eq!(items.len(), 1);
        assert_eq!(item_text(&items[0]), "first");
    }

    #[test]
    fn grouping_closes_on_type_change_and_blank_line() {
        let mixed = detect(&[line("- a"), line("1. b")]).expect("bullet list");
        assert_eq!(mixed.consumed, 1);
        let blank = detect(&[line("- a"), line(""), line("- b")]).expect("bullet list");
        assert_eq!(blank.consumed, 1);
    }

    #[test]
    fn start_and_confidence_come_from_the_numbered_run() {
        let found = detect(&[line("3. third"), line("4. fourth")]).expect("numbered list");
        let (_, start, items) = list_kind(&found.events[0]);
        assert_eq!(start, 3);
        assert_eq!(items.len(), 2);
        assert_eq!(confidence(&found.events[0]), LIST_CONFIDENCE);
        assert_eq!(rule(&found.events[0]), Some(RULE_LIST_NUMBERED));
        assert_eq!(
            marker_tokens(&found.events[0]),
            vec!["3.".to_owned(), "4.".to_owned()]
        );
    }

    #[test]
    fn session_accumulates_items_across_windows() {
        let mut lines: Vec<String> = (0..14).map(|i| format!("- item {i}")).collect();
        lines.push("plain tail".into());
        let (mut session, consumed) = Session::start(&lines[..3]).expect("list");
        assert_eq!(consumed, 3);
        for line in &lines[3..] {
            if !session.push_line(line) {
                break;
            }
        }
        let event = session.finish();
        let (_, _, items) = list_kind(&event);
        assert_eq!(items.len(), 14);
        assert!(items.iter().all(|item| item.depth == 0));
        assert_eq!(marker_tokens(&event).len(), 14);
    }

    #[test]
    fn depth_is_normalized_by_the_median_gap_and_clamped() {
        let found = detect(&[
            line("- a"),
            line("  - b"),
            line("    - c"),
            line("        - d"),
        ])
        .expect("nested list");
        let (_, _, items) = list_kind(&found.events[0]);
        let depths: Vec<u8> = items.iter().map(|item| item.depth).collect();
        assert_eq!(depths, vec![0, 1, 2, 4]);

        let mixed = detect(&[line("- a"), line(" \t- b")]).expect("mixed indent");
        let (_, _, items) = list_kind(&mixed.events[0]);
        assert_eq!(items[1].depth, 1);

        let deep = detect(&[
            line("- a"),
            line("  - b"),
            line("    - c"),
            line(&format!("{}- d", " ".repeat(2000))),
        ])
        .expect("deep list");
        let (_, _, items) = list_kind(&deep.events[0]);
        assert_eq!(items[3].depth, 255);
    }

    #[test]
    fn depth_is_relative_to_the_minimum_indent() {
        let shifted_spaces = detect(&[line("    - a"), line("      - b"), line("        - c")])
            .expect("shifted list");
        let (_, _, items) = list_kind(&shifted_spaces.events[0]);
        assert_eq!(
            items.iter().map(|item| item.depth).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );

        let shifted_tabs =
            detect(&[line("\t- a"), line("\t\t- b"), line("\t\t\t- c")]).expect("tab-shifted list");
        let (_, _, items) = list_kind(&shifted_tabs.events[0]);
        assert_eq!(
            items.iter().map(|item| item.depth).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );

        let shifted_mixed = detect(&[line("  - a"), line("      - b"), line("      - c")])
            .expect("mixed shifted list");
        let (_, _, items) = list_kind(&shifted_mixed.events[0]);
        assert_eq!(
            items.iter().map(|item| item.depth).collect::<Vec<_>>(),
            vec![0, 1, 1]
        );
    }

    #[test]
    fn tab_nesting_produces_unit_depths() {
        let found =
            detect(&[line("- a"), line("\t- b"), line("\t\t- c")]).expect("tab-nested list");
        let (_, _, items) = list_kind(&found.events[0]);
        assert_eq!(
            items.iter().map(|item| item.depth).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn checkbox_markers_keep_original_separator_whitespace() {
        for (input, expected_marker, task, expected_text) in [
            ("- [ ] done", "- [ ]", Some(false), "done"),
            ("- [x] done", "- [x]", Some(true), "done"),
            ("- [X] done", "- [X]", Some(true), "done"),
            ("-\t[x] done", "-\t[x]", Some(true), "done"),
            ("*  \t[ ] done", "*  \t[ ]", Some(false), "done"),
            ("1)\t[X]\tdone", "1)\t[X]", Some(true), "done"),
            ("-\t[x]", "-\t[x]", Some(true), ""),
        ] {
            let found = detect(&[line(input)]).unwrap_or_else(|| panic!("task list for {input:?}"));
            let (_, _, items) = list_kind(&found.events[0]);
            assert_eq!(items.len(), 1, "{input:?}");
            assert_eq!(items[0].task, task, "{input:?}");
            assert_eq!(item_text(&items[0]), expected_text, "{input:?}");
            assert_eq!(
                marker_tokens(&found.events[0]),
                vec![expected_marker],
                "{input:?}"
            );
        }
    }

    #[test]
    fn localized_yo_ordered_markers_are_supported() {
        for marker in ["ё)", "Ё)"] {
            assert!(is_marker_line(&format!("{marker} item")));
            assert!(!is_decimal_numbered_line(&format!("{marker} item")));
            let found = detect(&[line(&format!("{marker} item"))])
                .unwrap_or_else(|| panic!("marker {marker} must be recognized"));
            let (ordered, start, items) = list_kind(&found.events[0]);
            assert!(ordered, "{marker}");
            assert_eq!(start, 1, "{marker}");
            assert_eq!(items.len(), 1, "{marker}");
            assert_eq!(item_text(&items[0]), "item", "{marker}");
            assert_eq!(marker_tokens(&found.events[0]), vec![marker], "{marker}");
            assert_eq!(rule(&found.events[0]), Some(RULE_LIST_NUMBERED));
        }

        let series = detect(&[line("ё) one"), line("Ё) two")]).expect("ё/Ё series");
        let (ordered, start, items) = list_kind(&series.events[0]);
        assert!(ordered);
        assert_eq!(start, 1);
        assert_eq!(items.len(), 2);
        assert_eq!(marker_tokens(&series.events[0]), vec!["ё)", "Ё)"]);
    }

    #[test]
    fn empty_markers_single_bullet_series_and_start() {
        assert!(detect(&[]).is_none());
        assert!(detect(&[line("")]).is_none());

        let bare = detect(&[line("-")]).expect("bare bullet");
        let (ordered, _, items) = list_kind(&bare.events[0]);
        assert!(!ordered);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].depth, 0);
        assert_eq!(item_text(&items[0]), "");
        assert_eq!(marker_tokens(&bare.events[0]), vec!["-"]);

        let trailing_space = detect(&[line("- ")]).expect("empty bullet item");
        let (_, _, items) = list_kind(&trailing_space.events[0]);
        assert_eq!(items.len(), 1);
        assert_eq!(item_text(&items[0]), "");

        assert!(detect(&[line("1.")]).is_none());
        let empty_series = detect(&[line("1."), line("2.")]).expect("empty numbered series");
        let (ordered, start, items) = list_kind(&empty_series.events[0]);
        assert!(ordered);
        assert_eq!(start, 1);
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item_text(item).is_empty()));
        assert_eq!(marker_tokens(&empty_series.events[0]), vec!["1.", "2."]);

        let numbered_start = detect(&[line("10) a"), line("11) b")]).expect("numbered run");
        let (ordered, start, items) = list_kind(&numbered_start.events[0]);
        assert!(ordered);
        assert_eq!(start, 10);
        assert_eq!(items.len(), 2);
        assert_eq!(item_text(&items[0]), "a");
        assert_eq!(marker_tokens(&numbered_start.events[0]), vec!["10)", "11)"]);

        let tab_separated = detect(&[line("-\ta"), line("-\tb")]).expect("tab-separated run");
        assert_eq!(marker_tokens(&tab_separated.events[0]), vec!["-", "-"]);
        let (_, _, items) = list_kind(&tab_separated.events[0]);
        assert_eq!(item_text(&items[0]), "a");
        assert_eq!(item_text(&items[1]), "b");
    }

    #[test]
    fn session_preserves_relative_depths_and_tokens_across_windows() {
        let lines: Vec<String> = (0..14)
            .map(|index| {
                let indent = if index % 2 == 0 { "    " } else { "      " };
                let checkbox = if index % 2 == 0 { "[x]" } else { "[ ]" };
                format!("{indent}-\t{checkbox} item {index}")
            })
            .collect();
        let (mut session, consumed) = Session::start(&lines[..3]).expect("shifted list");
        assert_eq!(consumed, 3);
        for line in &lines[3..] {
            assert!(session.push_line(line));
        }
        let event = session.finish();
        let (_, _, items) = list_kind(&event);
        assert_eq!(items.len(), 14);
        assert_eq!(
            items.iter().map(|item| item.depth).collect::<Vec<_>>(),
            (0..14)
                .map(|index| u8::from(index % 2 != 0))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            marker_tokens(&event),
            (0..14)
                .map(|index| format!("-\t{}", if index % 2 == 0 { "[x]" } else { "[ ]" }))
                .collect::<Vec<_>>()
        );
        assert_eq!(item_text(&items[0]), "item 0");
    }
}
