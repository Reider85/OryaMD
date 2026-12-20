//! Shared thresholds and deterministic rule names of the MVP detectors.

use oryamd_core::{AnnotationValue, Annotations, IrEvent, ANNOTATION_CONFIDENCE, ANNOTATION_RULE};

pub(crate) const WINDOW_MAX_LINES: usize = 8;
pub(crate) const WINDOW_MAX_BYTES: usize = 1024 * 1024;

pub(crate) const HEADING_MAX_CHARS: usize = 120;
/// Minimum confidence for a heading rule to be accepted.
pub(crate) const HEADING_MIN_CONFIDENCE: f64 = 0.80;
pub(crate) const HEADING_CONFIDENCE: f64 = 0.85;
pub(crate) const HEADING_UNDERLINE_CONFIDENCE: f64 = 0.98;
pub(crate) const HEADING_NUMBERING_CONFIDENCE: f64 = 0.90;
pub(crate) const LIST_CONFIDENCE: f64 = 0.88;
pub(crate) const LIST_SINGLE_CONFIDENCE: f64 = 0.86;
pub(crate) const TABLE_CONFIDENCE: f64 = 0.72;

pub(crate) const RULE_TABLE_SEPARATOR: &str = "table_separator";
pub(crate) const RULE_TABLE_CONSISTENT: &str = "table_consistent";
pub(crate) const RULE_LIST_BULLET: &str = "list_bullet";
pub(crate) const RULE_LIST_NUMBERED: &str = "list_numbered";
pub(crate) const RULE_HEADING_UNDERLINE: &str = "heading_underline";
pub(crate) const RULE_HEADING_NUMBERING: &str = "heading_numbering";
pub(crate) const RULE_HEADING_SHORT_LINE: &str = "heading_short_line";
pub(crate) const RULE_REMAINDER: &str = "remainder";

pub(crate) struct Detection {
    pub(crate) events: Vec<IrEvent>,
    pub(crate) consumed: usize,
}

pub(crate) fn detection(events: Vec<IrEvent>, consumed: usize) -> Detection {
    Detection { events, consumed }
}

pub(crate) fn with_detection(annotations: &mut Annotations, confidence: f64, rule: &str) {
    annotations.insert(
        ANNOTATION_CONFIDENCE.to_owned(),
        AnnotationValue::Float(confidence),
    );
    annotations.insert(
        ANNOTATION_RULE.to_owned(),
        AnnotationValue::Str(rule.to_owned()),
    );
}
