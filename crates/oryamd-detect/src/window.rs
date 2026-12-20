//! Bounded lookahead window over the lines of a single raw paragraph.

use oryamd_core::{Annotations, Block, BlockKind, SourceKind, Span};

use crate::rules::{with_detection, RULE_REMAINDER};

pub(crate) fn paragraph_text(block: &Block) -> Option<String> {
    let BlockKind::Paragraph { spans } = &block.kind else {
        return None;
    };
    let mut text = String::new();
    for span in spans {
        match span {
            Span::Text(part) => text.push_str(part),
            _ => return None,
        }
    }
    Some(text)
}

pub(crate) fn split_lines(text: &str) -> Vec<String> {
    text.split('\n').map(str::to_owned).collect()
}

pub(crate) fn take_window(
    lines: &[String],
    max_lines: usize,
    max_bytes: usize,
) -> (Vec<String>, Vec<String>) {
    let mut bytes = 0usize;
    for (count, (index, line)) in lines.iter().enumerate().enumerate() {
        let addition = line.len().saturating_add(usize::from(index != 0));
        if count > 0 && (count >= max_lines || bytes.saturating_add(addition) > max_bytes) {
            return (lines[..count].to_vec(), lines[count..].to_vec());
        }
        bytes = bytes.saturating_add(addition);
    }
    (lines.to_vec(), Vec::new())
}

pub(crate) fn remainder_block(lines: &[String]) -> Block {
    let mut annotations = Annotations::new();
    with_detection(&mut annotations, 1.0, RULE_REMAINDER);
    Block::with_annotations(
        BlockKind::Paragraph {
            spans: vec![Span::Text(lines.join("\n"))],
        },
        SourceKind::Detected,
        annotations,
    )
}

#[cfg(test)]
mod tests {
    use oryamd_core::{AnnotationValue, ANNOTATION_CONFIDENCE, ANNOTATION_RULE};

    use super::*;

    fn confidence_annotation(annotations: &Annotations) -> Option<f64> {
        match annotations.get(ANNOTATION_CONFIDENCE) {
            Some(AnnotationValue::Float(value)) => Some(*value),
            _ => None,
        }
    }

    #[test]
    fn paragraph_text_accepts_only_plain_spans() {
        let plain = Block::new(
            BlockKind::Paragraph {
                spans: vec![Span::Text("a\nb".into())],
            },
            SourceKind::Raw,
        );
        assert_eq!(paragraph_text(&plain).as_deref(), Some("a\nb"));

        let styled = Block::new(
            BlockKind::Paragraph {
                spans: vec![Span::Bold(vec![Span::Text("x".into())])],
            },
            SourceKind::Native,
        );
        assert_eq!(paragraph_text(&styled), None);
    }

    #[test]
    fn split_lines_roundtrips_with_join() {
        let text = "one\ntwo\n";
        assert_eq!(split_lines(text).join("\n"), text);
    }

    #[test]
    fn take_window_respects_both_limits_and_keeps_one_line() {
        let lines: Vec<String> = (0..20).map(|i| format!("line{i}")).collect();
        let (window, rest) = take_window(&lines, 8, 1024);
        assert_eq!(window.len(), 8);
        assert_eq!(rest.len(), 12);

        let (window, rest) = take_window(&lines, 8, 1);
        assert_eq!(window.len(), 1);
        assert_eq!(rest.len(), 19);

        let (window, rest) = take_window(&lines, 100, 1024 * 1024);
        assert_eq!(window.len(), 20);
        assert!(rest.is_empty());
    }

    #[test]
    fn remainder_is_marked_detected_and_preserves_text() {
        let block = remainder_block(&["tail".into()]);
        assert_eq!(block.source, SourceKind::Detected);
        assert_eq!(paragraph_text(&block).as_deref(), Some("tail"));
        assert_eq!(confidence_annotation(&block.annotations), Some(1.0));
        assert_eq!(
            block.annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str(RULE_REMAINDER.into()))
        );
    }
}
