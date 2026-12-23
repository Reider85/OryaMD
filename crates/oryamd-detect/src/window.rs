//! Bounded lookahead cursor over the lines of a single raw paragraph.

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

/// Cursor over the lines of one paragraph, never holding more than one window
/// of parsed lines at a time.
///
/// The paragraph text itself is the already-received input `Block`; advancing
/// the cursor only moves a byte offset, so analyzing long paragraphs does not
/// collect the document or duplicate its lines. Consuming lines returns the
/// exact source slice (including newline characters) so emitted paragraphs
/// preserve the original text byte-for-byte.
pub(crate) struct Cursor {
    text: String,
    offset: usize,
    source: SourceKind,
    annotations: Annotations,
    detected: bool,
}

impl Cursor {
    pub(crate) fn new(text: String, source: SourceKind, annotations: Annotations) -> Self {
        Self {
            text,
            offset: 0,
            source,
            annotations,
            detected: false,
        }
    }

    /// Marks that a structure was already detected in this paragraph, so any
    /// remaining text is emitted as a detected remainder and is not re-analyzed
    /// by a second `analyze(auto)` pass.
    pub(crate) fn mark_detected(&mut self) {
        self.detected = true;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.offset >= self.text.len()
    }

    pub(crate) fn at_start(&self) -> bool {
        self.offset == 0
    }

    /// Returns up to `max_lines` / `max_bytes` of text starting from the
    /// current offset. A single oversized line is still returned.
    ///
    /// The cursor is not advanced: the coordinator decides how many lines are
    /// consumed and calls [`Self::consume_lines`] or [`Self::advance_lines`],
    /// which allows a small overlap between consecutive windows so that
    /// structures crossing a window boundary are not missed.
    pub(crate) fn window(&self, max_lines: usize, max_bytes: usize) -> Vec<String> {
        let mut lines = Vec::new();
        let mut pos = self.offset;
        let mut bytes = 0usize;
        while pos <= self.text.len() {
            let end = self.text[pos..]
                .find('\n')
                .map(|index| pos + index)
                .unwrap_or(self.text.len());
            let line = &self.text[pos..end];
            let addition = line.len().saturating_add(usize::from(!lines.is_empty()));
            if !lines.is_empty()
                && (lines.len() >= max_lines || bytes.saturating_add(addition) > max_bytes)
            {
                break;
            }
            bytes = bytes.saturating_add(addition);
            lines.push(line.to_owned());
            if end == self.text.len() {
                break;
            }
            pos = end + 1;
        }
        lines
    }

    /// Whether there is unparsed text after `count` lines of the current window.
    pub(crate) fn has_more_after(&self, count: usize) -> bool {
        self.offset_after(count) < self.text.len()
    }

    /// Advances past `count` lines without allocating.
    pub(crate) fn advance_lines(&mut self, count: usize) {
        self.offset = self.offset_after(count);
    }

    /// Advances past `count` lines and returns their exact source text.
    pub(crate) fn consume_lines(&mut self, count: usize) -> String {
        let next = self.offset_after(count);
        let slice = self.text[self.offset..next].to_owned();
        self.offset = next;
        slice
    }

    /// Builds a bounded paragraph from an exact slice of unconsumed text.
    ///
    /// Before any structure has been found the original `SourceKind` and
    /// annotations are kept; afterwards the tail is marked as a detected
    /// remainder so a second `analyze(auto)` pass leaves it untouched.
    pub(crate) fn paragraph_block(&self, text: String) -> Block {
        if self.detected {
            let mut annotations = Annotations::new();
            with_detection(&mut annotations, 1.0, RULE_REMAINDER);
            return Block::with_annotations(
                BlockKind::Paragraph {
                    spans: vec![Span::Text(text)],
                },
                SourceKind::Detected,
                annotations,
            );
        }
        Block::with_annotations(
            BlockKind::Paragraph {
                spans: vec![Span::Text(text)],
            },
            self.source.clone(),
            self.annotations.clone(),
        )
    }

    fn offset_after(&self, count: usize) -> usize {
        let mut pos = self.offset;
        for _ in 0..count {
            if pos >= self.text.len() {
                break;
            }
            match self.text[pos..].find('\n') {
                Some(index) => pos = pos + index + 1,
                None => {
                    pos = self.text.len();
                    break;
                }
            }
        }
        pos.min(self.text.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn cursor_windows_cover_the_whole_text_in_order() {
        for text in [
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten",
            "one\ntwo\n",
            "single",
            "1\n",
            "",
        ] {
            let mut cursor = Cursor::new(text.to_owned(), SourceKind::Raw, Annotations::new());
            let mut collected = String::new();
            while !cursor.is_empty() {
                let view = cursor.window(3, 1024 * 1024);
                assert!(!view.is_empty(), "progress required for {text:?}");
                let carry = if cursor.has_more_after(view.len()) {
                    2.min(view.len().saturating_sub(1))
                } else {
                    0
                };
                collected.push_str(&cursor.consume_lines(view.len() - carry));
            }
            assert_eq!(collected, text, "roundtrip for {text:?}");
        }
    }

    #[test]
    fn cursor_window_respects_both_limits_and_keeps_one_line() {
        let text = (0..20)
            .map(|index| format!("line{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let cursor = Cursor::new(text.clone(), SourceKind::Raw, Annotations::new());
        assert_eq!(cursor.window(8, 1024 * 1024).len(), 8);
        assert_eq!(cursor.window(8, 1).len(), 1);
        assert_eq!(cursor.window(100, 1024 * 1024).len(), 20);
        assert!(cursor.has_more_after(8));

        let mut cursor = Cursor::new(text, SourceKind::Raw, Annotations::new());
        assert_eq!(
            cursor.consume_lines(8),
            "line0\nline1\nline2\nline3\nline4\nline5\nline6\nline7\n"
        );
        assert_eq!(cursor.window(8, 1024 * 1024)[0], "line8");
        assert!(!cursor.has_more_after(12));
    }
}
