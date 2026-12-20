//! Internal bullet and numbered list detector (tier 0/1, MVP scope).

use oryamd_core::{
    AnnotationValue, Annotations, Block, BlockKind, IrEvent, ListItem, SourceKind, Span,
    ANNOTATION_ORIGINAL_MARKER,
};

use crate::rules::{
    detection, with_detection, Detection, LIST_CONFIDENCE, LIST_SINGLE_CONFIDENCE,
    RULE_LIST_BULLET, RULE_LIST_NUMBERED,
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
    } else if ('а'..='я').contains(&first) && rest[first.len_utf8()..].starts_with(')') {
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

    let checkbox = if let Some(after) = text.strip_prefix("[ ]") {
        Some((false, after))
    } else {
        text.strip_prefix("[x]")
            .or_else(|| text.strip_prefix("[X]"))
            .map(|after| (true, after))
    };
    let task = checkbox.map(|(value, _)| value);
    if let Some((_, after)) = checkbox {
        if !after.is_empty() && !after.starts_with(char::is_whitespace) {
            return None;
        }
        token.push_str(if task == Some(true) { " [x]" } else { " [ ]" });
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

pub(crate) fn detect(lines: &[String]) -> Option<Detection> {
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

    let mut indents: Vec<usize> = raw.iter().map(|marker| marker.indent).collect();
    indents.sort_unstable();
    indents.dedup();
    let mut steps: Vec<usize> = indents
        .windows(2)
        .map(|window| window[1] - window[0])
        .filter(|step| *step > 0)
        .collect();
    steps.sort_unstable();
    let step = steps.first().copied().unwrap_or(0);
    let step = if step == 0 { 4 } else { steps[steps.len() / 2] };

    let items: Vec<ListItem> = raw
        .iter()
        .map(|marker| ListItem {
            depth: (marker.indent / step).min(255) as u8,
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

    let block = Block::with_annotations(
        BlockKind::List {
            ordered,
            start: first.start,
            items,
        },
        SourceKind::Detected,
        annotations,
    );
    Some(detection(vec![IrEvent::Block(block)], raw.len()))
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
        assert!(!is_marker_line("plain text"));
        assert!(!is_marker_line("---"));
    }
}
