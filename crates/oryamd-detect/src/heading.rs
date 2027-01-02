//! Internal heading detector (tier 0/1, MVP scope).
//!
//! A candidate is a trimmed line shorter than 120 Unicode characters that does
//! not end with a dot unless it matches a numbering pattern, and that is not a
//! list marker or a table row. Rules are tried in a fixed order with an early
//! exit: an underline of at least three `=` (level 1) or `-` (level 2) scores
//! 0.98, numbering (`Глава N`, `N.`, `N.M.`, `N.M.K.`) scores 0.90, and a single
//! short line forming a whole paragraph scores 0.85. A rule is accepted only
//! when its confidence is at least 0.80; candidates rejected by the guards
//! (too long, dotted, list or table lines) therefore score below the threshold.
//! Underline markup is not emitted as text but preserved in `source_syntax`.
//! No `DocProfile` is used: all evidence is local to the current line window.

use oryamd_core::{
    AnnotationValue, Annotations, Block, BlockKind, IrEvent, SourceKind, Span,
    ANNOTATION_SOURCE_SYNTAX,
};

use crate::list::{is_decimal_numbered_line, is_marker_line};
use crate::rules::{
    detection, with_detection, Detection, HEADING_CONFIDENCE, HEADING_MAX_CHARS,
    HEADING_MIN_CONFIDENCE, HEADING_NUMBERING_CONFIDENCE, HEADING_UNDERLINE_CONFIDENCE,
    RULE_HEADING_NUMBERING, RULE_HEADING_SHORT_LINE, RULE_HEADING_UNDERLINE,
};
use crate::table::is_table_candidate;

/// Detects structural headings (underline and numbering) inside a window.
///
/// The single-short-line rule is intentionally excluded: it applies only when
/// the whole input paragraph is one line (see [`detect`]), not to an arbitrary
/// window or tail of a multi-line paragraph.
pub(crate) fn detect_in_window(lines: &[String]) -> Option<Detection> {
    let first = lines.first()?;
    if !is_candidate(first) {
        return None;
    }
    if let Some(second) = lines.get(1) {
        if let Some(level) = underline_level(second) {
            return build(
                first,
                level,
                Some(second.clone()),
                HEADING_UNDERLINE_CONFIDENCE,
                RULE_HEADING_UNDERLINE,
                2,
            );
        }
    }
    if let Some(level) = numbering_level(first) {
        return build(
            first,
            level,
            None,
            HEADING_NUMBERING_CONFIDENCE,
            RULE_HEADING_NUMBERING,
            1,
        );
    }
    None
}

/// Detects headings in a whole paragraph, including the single-short-line rule.
pub(crate) fn detect(lines: &[String]) -> Option<Detection> {
    if let Some(found) = detect_in_window(lines) {
        return Some(found);
    }
    let first = lines.first()?;
    if !is_candidate(first) {
        return None;
    }
    if lines.len() == 1 {
        return build(
            first,
            1,
            None,
            HEADING_CONFIDENCE,
            RULE_HEADING_SHORT_LINE,
            1,
        );
    }
    None
}

fn build(
    line: &str,
    level: u8,
    syntax: Option<String>,
    confidence: f64,
    rule: &str,
    consumed: usize,
) -> Option<Detection> {
    if confidence < HEADING_MIN_CONFIDENCE {
        return None;
    }
    let mut annotations = Annotations::new();
    with_detection(&mut annotations, confidence, rule);
    if let Some(syntax) = syntax {
        annotations.insert(
            ANNOTATION_SOURCE_SYNTAX.to_owned(),
            AnnotationValue::Str(syntax),
        );
    }
    let block = Block::with_annotations(
        BlockKind::Heading {
            level: level.clamp(1, 6),
            spans: vec![Span::Text(line.to_owned())],
        },
        SourceKind::Detected,
        annotations,
    );
    Some(detection(vec![IrEvent::Block(block)], consumed))
}

pub(crate) fn is_candidate(line: &str) -> bool {
    let trimmed = line.trim();
    let length = trimmed.chars().count();
    if length == 0 || length >= HEADING_MAX_CHARS {
        return false;
    }
    if is_table_candidate(line) || (is_marker_line(line) && !is_decimal_numbered_line(line)) {
        return false;
    }
    if trimmed.starts_with('=') || trimmed.starts_with('-') {
        return false;
    }
    if trimmed.ends_with('.') && numbering_level(line).is_none() {
        return false;
    }
    true
}

fn underline_level(line: &str) -> Option<u8> {
    let mut chars = line.trim().chars();
    let first = chars.next()?;
    if !matches!(first, '=' | '-') {
        return None;
    }
    let mut count = 1usize;
    for ch in chars {
        if ch != first {
            return None;
        }
        count += 1;
    }
    (count >= 3).then_some(if first == '=' { 1 } else { 2 })
}

fn numbering_level(line: &str) -> Option<u8> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed
        .strip_prefix("Глава ")
        .or_else(|| trimmed.strip_prefix("глава "))
    {
        if rest.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
            return Some(1);
        }
    }
    let mut remainder = trimmed;
    let mut level = 0usize;
    loop {
        let digits: String = remainder
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            break;
        }
        let after = &remainder[digits.len()..];
        let Some(after) = after.strip_prefix('.') else {
            break;
        };
        level += 1;
        remainder = after.trim_start();
        if remainder.is_empty() {
            break;
        }
    }
    (level > 0).then_some(level.min(6) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> String {
        text.to_owned()
    }

    fn heading(event: &IrEvent) -> (u8, String, String, f64) {
        match event {
            IrEvent::Block(block) => {
                let (level, text) = match &block.kind {
                    BlockKind::Heading { level, spans } => (*level, spans_text(spans)),
                    other => panic!("expected heading, got {other:?}"),
                };
                let syntax = match block.annotations.get(ANNOTATION_SOURCE_SYNTAX) {
                    Some(AnnotationValue::Str(value)) => value.clone(),
                    _ => String::new(),
                };
                let confidence = match block.annotations.get(oryamd_core::ANNOTATION_CONFIDENCE) {
                    Some(AnnotationValue::Float(value)) => *value,
                    _ => 0.0,
                };
                (level, text, syntax, confidence)
            }
            other => panic!("expected heading, got {other:?}"),
        }
    }

    fn rule(event: &IrEvent) -> &str {
        match event {
            IrEvent::Block(block) => match block.annotations.get(oryamd_core::ANNOTATION_RULE) {
                Some(AnnotationValue::Str(value)) => value,
                _ => "",
            },
            _ => "",
        }
    }

    fn spans_text(spans: &[Span]) -> String {
        spans
            .iter()
            .map(|span| match span {
                Span::Text(text) | Span::Code(text) => text.clone(),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn underline_and_numbering_levels() {
        let found = detect(&[line("Title"), line("===")]).expect("level 1");
        let (level, text, syntax, confidence) = heading(&found.events[0]);
        assert_eq!((level, text.as_str(), syntax.as_str()), (1, "Title", "==="));
        assert!(confidence > 0.8);
        assert_eq!(found.consumed, 2);

        let found = detect(&[line("Title"), line("---")]).expect("level 2");
        assert_eq!(heading(&found.events[0]).0, 2);

        assert_eq!(
            detect(&[line("1. Section")]).map(|d| heading(&d.events[0]).0),
            Some(1)
        );
        assert_eq!(
            detect(&[line("1.1. Sub")]).map(|d| heading(&d.events[0]).0),
            Some(2)
        );
        assert_eq!(
            detect(&[line("1.2.3. Deep")]).map(|d| heading(&d.events[0]).0),
            Some(3)
        );
        assert_eq!(
            detect(&[line("Глава 3")]).map(|d| heading(&d.events[0]).0),
            Some(1)
        );
    }

    #[test]
    fn standalone_short_line_is_a_heading() {
        let found = detect(&[line("Introduction")]).expect("heading");
        assert_eq!(heading(&found.events[0]).0, 1);
        assert_eq!(found.consumed, 1);
    }

    #[test]
    fn non_headings_are_rejected() {
        assert!(detect(&[line("This is content.")]).is_none());
        assert!(detect(&[line(&"x".repeat(121))]).is_none());
        assert!(detect(&[line("| a | b |")]).is_none());
        assert!(detect(&[line("- item")]).is_none());
        assert!(detect(&[line("=== Section 2 ===")]).is_none());
        assert!(detect(&[line("Some text"), line("more text")]).is_none());
    }

    #[test]
    fn confidence_threshold_is_explicit_and_rejected_lines_are_below_it() {
        const _: () = assert!(HEADING_UNDERLINE_CONFIDENCE > HEADING_MIN_CONFIDENCE);
        const _: () = assert!(HEADING_NUMBERING_CONFIDENCE > HEADING_MIN_CONFIDENCE);
        const _: () = assert!(HEADING_CONFIDENCE > HEADING_MIN_CONFIDENCE);
        assert_eq!(HEADING_MIN_CONFIDENCE, 0.80);

        for candidate in [
            "This is content.".to_owned(),
            "x".repeat(121),
            "| a | b |".to_owned(),
            "- item".to_owned(),
            "=== Section 2 ===".to_owned(),
        ] {
            assert!(
                detect(std::slice::from_ref(&candidate)).is_none(),
                "{candidate}"
            );
        }
    }

    #[test]
    fn rules_and_syntax_are_recorded_with_early_exit() {
        let underlined = detect(&[line("Title"), line("---")]).expect("heading");
        let (level, text, syntax, confidence) = heading(&underlined.events[0]);
        assert_eq!((level, text.as_str(), syntax.as_str()), (2, "Title", "---"));
        assert!(confidence > 0.8);
        assert_eq!(rule(&underlined.events[0]), RULE_HEADING_UNDERLINE);

        let numbered = detect(&[line("1.2. Sub")]).expect("heading");
        let (_, text, _, confidence) = heading(&numbered.events[0]);
        assert_eq!(text, "1.2. Sub");
        assert!(confidence > 0.8);
        assert_eq!(rule(&numbered.events[0]), RULE_HEADING_NUMBERING);

        let short = detect(&[line("Introduction")]).expect("heading");
        assert!(heading(&short.events[0]).3 > 0.8);
        assert_eq!(rule(&short.events[0]), RULE_HEADING_SHORT_LINE);

        let early = detect(&[line("1. Title"), line("===")]).expect("heading");
        assert_eq!(heading(&early.events[0]).0, 1);
        assert_eq!(rule(&early.events[0]), RULE_HEADING_UNDERLINE);
    }
}
