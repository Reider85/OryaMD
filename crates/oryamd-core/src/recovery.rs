//! Helpers for recovering from corrupt input without losing source characters.
//!
//! A decoder that cannot interpret a fragment converts it into an
//! [`BlockKind::Unknown`] block through [`recover_corrupt_block`], which reports
//! a single WARN event and a bounded DEBUG fragment. The original text is kept
//! verbatim, so the character-preservation invariant of the pipeline holds.

use tracing::{debug, warn};

use crate::ir::{
    AnnotationValue, Annotations, Block, BlockKind, SourceKind, ANNOTATION_RULE,
    ANNOTATION_SOURCE_SYNTAX,
};

/// Maximum number of bytes of a fragment included in a DEBUG log event.
const LOG_FRAGMENT_MAX_BYTES: usize = 200;

/// Returns a prefix of `text` of at most `max_bytes` bytes that ends on a UTF-8
/// character boundary.
///
/// This keeps diagnostic messages bounded and never logs a whole document.
pub fn bounded_fragment(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Converts an uninterpretable fragment into an IR block without losing text.
///
/// The `raw` text is preserved verbatim in [`BlockKind::Unknown`] and the
/// recovery rule is recorded in the block annotations. One WARN event reports
/// the reason and byte count; a DEBUG event adds a fragment truncated to 200
/// bytes. The caller is responsible for bounding `raw` (for example to
/// [`crate::PARAGRAPH_MAX_BYTES`]).
pub fn recover_corrupt_block(raw: String, reason: &str, hint: Option<String>) -> Block {
    warn!(
        target: "oryamd_core::recovery",
        reason = reason,
        byte_len = raw.len(),
        "recovered corrupt input as an Unknown block"
    );
    debug!(
        target: "oryamd_core::recovery",
        fragment = bounded_fragment(&raw, LOG_FRAGMENT_MAX_BYTES),
        "recovered fragment"
    );

    let mut annotations = Annotations::new();
    annotations.insert(
        ANNOTATION_RULE.into(),
        AnnotationValue::Str("recovery".into()),
    );
    annotations.insert(
        ANNOTATION_SOURCE_SYNTAX.into(),
        AnnotationValue::Str(reason.into()),
    );
    Block::with_annotations(
        BlockKind::Unknown { raw, hint },
        SourceKind::Raw,
        annotations,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_fragment_respects_character_boundaries() {
        let text = "Привет, мир!";
        assert_eq!(bounded_fragment(text, 200), text);
        let fragment = bounded_fragment(text, 5);
        assert!(fragment.len() <= 5);
        assert!(text.starts_with(fragment));
        assert!(std::str::from_utf8(fragment.as_bytes()).is_ok());
        assert_eq!(bounded_fragment("abc", 0), "");
    }

    #[test]
    fn recovery_preserves_text_and_records_the_rule() {
        let block = recover_corrupt_block("a\0b".into(), "control_characters", None);
        assert_eq!(block.source, SourceKind::Raw);
        match &block.kind {
            BlockKind::Unknown { raw, hint } => {
                assert_eq!(raw, "a\0b");
                assert_eq!(hint, &None);
            }
            other => panic!("expected an Unknown block, got {other:?}"),
        }
        assert_eq!(
            block.annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str("recovery".into()))
        );
        assert_eq!(
            block.annotations.get(ANNOTATION_SOURCE_SYNTAX),
            Some(&AnnotationValue::Str("control_characters".into()))
        );
    }
}
