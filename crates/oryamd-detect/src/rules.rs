//! Shared thresholds, cascade calibration and deterministic rule names.
//!
//! The sensitivity thresholds are centralized in [`CascadeThresholds`] and
//! [`thresholds_for`]. Default `Normal` keeps every MVP-accepted table, `Low`
//! demands a stronger confirmation, and `High` permits shorter/lower-confidence
//! candidates:
//!
//! | sensitivity | accept | min rows (tier 1) | X-grid min rows / columns (tier 2) |
//! |---|---|---|---|
//! | `Low` | 0.85 | 3 | 4 / 3 |
//! | `Normal` | 0.72 | 3 | 3 / 3 |
//! | `High` | 0.60 | 2 | 3 / 2 |

use oryamd_core::{
    AnnotationValue, Annotations, Evidence, IrEvent, TableSensitivity, ANNOTATION_CONFIDENCE,
    ANNOTATION_RULE,
};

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
/// Base score for a run of consistent delimiter-separated lines.
pub(crate) const TABLE_CONFIDENCE: f64 = 0.72;
/// Score bonus for a recognized pipe separator row.
pub(crate) const TABLE_SEPARATOR_BONUS: f64 = 0.05;
/// Score bonus per data row beyond the first, capped at 20 rows.
pub(crate) const TABLE_ROW_BONUS: f64 = 0.01;
/// Upper bound of the deterministic table confidence.
pub(crate) const TABLE_CONFIDENCE_MAX: f64 = 0.99;
pub(crate) const RULE_TABLE_SEPARATOR: &str = "table_separator";
pub(crate) const RULE_TABLE_CONSISTENT: &str = "table_consistent";
pub(crate) const RULE_LIST_BULLET: &str = "list_bullet";
pub(crate) const RULE_LIST_NUMBERED: &str = "list_numbered";
pub(crate) const RULE_HEADING_UNDERLINE: &str = "heading_underline";
pub(crate) const RULE_HEADING_NUMBERING: &str = "heading_numbering";
pub(crate) const RULE_HEADING_SHORT_LINE: &str = "heading_short_line";
pub(crate) const RULE_REMAINDER: &str = "remainder";

/// Thresholds of the table cascade for one [`TableSensitivity`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CascadeThresholds {
    /// Minimum confidence for early exit at tier 1.
    pub(crate) accept: f64,
    /// Minimum number of consistent delimiter rows at tier 1.
    pub(crate) min_rows: usize,
    /// Minimum number of aligned rows for a tier-2 X-grid.
    pub(crate) x_min_rows: usize,
    /// Minimum number of aligned columns for a tier-2 X-grid.
    pub(crate) x_min_columns: usize,
}

/// Returns the documented calibration table for `sensitivity`.
pub(crate) fn thresholds_for(sensitivity: TableSensitivity) -> CascadeThresholds {
    match sensitivity {
        TableSensitivity::Low => CascadeThresholds {
            accept: 0.85,
            min_rows: 3,
            x_min_rows: 4,
            x_min_columns: 3,
        },
        TableSensitivity::Normal => CascadeThresholds {
            accept: 0.72,
            min_rows: 3,
            x_min_rows: 3,
            x_min_columns: 3,
        },
        TableSensitivity::High => CascadeThresholds {
            accept: 0.60,
            min_rows: 2,
            x_min_rows: 3,
            x_min_columns: 2,
        },
    }
}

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

/// Records confidence together with versioned machine-readable evidence.
pub(crate) fn with_evidence(annotations: &mut Annotations, confidence: f64, evidence: &Evidence) {
    with_detection(annotations, confidence, &evidence.rule);
    annotations.extend(evidence.to_annotations());
}
