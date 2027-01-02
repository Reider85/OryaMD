//! Machine-readable structure decisions and their annotation encoding.
//!
//! [`Evidence`] and [`StructureDecision`] are the public view structures
//! described by ALPHA §2.2. They contain only names, numbers and booleans:
//! no arbitrary prose and no fragments of the source document. Evidence is
//! encoded into [`Annotations`] with fixed, sorted keys so that it can travel
//! with existing IR events before dedicated `confidence`/`evidence` fields are
//! introduced on [`Block`] and [`TableChunk`].

use std::collections::BTreeMap;

use crate::ir::{
    AnnotationValue, Annotations, Block, BlockKind, SourceKind, TableChunk, ANNOTATION_CONFIDENCE,
    ANNOTATION_RULE,
};

/// Version of the `Evidence` annotation schema.
///
/// A change to key names or value types must bump this constant.
pub const EVIDENCE_SCHEMA_VERSION: u32 = 1;

/// Annotation key for the evidence schema version.
pub const ANNOTATION_EVIDENCE_VERSION: &str = "evidence.version";
/// Annotation key for the cascade tier that produced the decision (`1`/`2`).
pub const ANNOTATION_EVIDENCE_TIER: &str = "evidence.tier";
/// Annotation key marking an incomplete/online document profile.
pub const ANNOTATION_EVIDENCE_INCOMPLETE: &str = "evidence.incomplete";
/// Prefix for machine-readable statistic entries.
pub const ANNOTATION_EVIDENCE_STAT_PREFIX: &str = "evidence.stat.";
/// Prefix for machine-readable threshold entries.
pub const ANNOTATION_EVIDENCE_THRESHOLD_PREFIX: &str = "evidence.threshold.";

/// Machine-readable evidence of one structural decision.
#[derive(Clone, Debug, PartialEq)]
pub struct Evidence {
    /// Deterministic rule identifier (snake_case, no free-form text).
    pub rule: String,
    /// Named statistics used by the rule, including `tier` and `incomplete`.
    pub stats: BTreeMap<String, AnnotationValue>,
    /// Named thresholds applied by the rule.
    pub thresholds: BTreeMap<String, AnnotationValue>,
}

impl Evidence {
    /// Creates an empty evidence record for `rule`.
    pub fn new(rule: impl Into<String>) -> Self {
        Self {
            rule: rule.into(),
            stats: BTreeMap::new(),
            thresholds: BTreeMap::new(),
        }
    }

    /// Records a statistic under a deterministic key.
    pub fn with_stat(mut self, key: impl Into<String>, value: AnnotationValue) -> Self {
        self.stats.insert(key.into(), value);
        self
    }

    /// Records a threshold under a deterministic key.
    pub fn with_threshold(mut self, key: impl Into<String>, value: AnnotationValue) -> Self {
        self.thresholds.insert(key.into(), value);
        self
    }

    /// Records the cascade tier and profile completeness in `stats`.
    pub fn with_cascade(mut self, tier: u8, incomplete: bool) -> Self {
        self.stats
            .insert("tier".to_owned(), AnnotationValue::Int(i64::from(tier)));
        self.stats
            .insert("incomplete".to_owned(), AnnotationValue::Bool(incomplete));
        self
    }

    /// Encodes this evidence into deterministic annotations.
    pub fn to_annotations(&self) -> Annotations {
        let mut out = Annotations::new();
        out.insert(
            ANNOTATION_EVIDENCE_VERSION.to_owned(),
            AnnotationValue::Int(i64::from(EVIDENCE_SCHEMA_VERSION)),
        );
        out.insert(
            ANNOTATION_RULE.to_owned(),
            AnnotationValue::Str(self.rule.clone()),
        );
        for (key, value) in &self.stats {
            out.insert(
                format!("{ANNOTATION_EVIDENCE_STAT_PREFIX}{key}"),
                value.clone(),
            );
        }
        for (key, value) in &self.thresholds {
            out.insert(
                format!("{ANNOTATION_EVIDENCE_THRESHOLD_PREFIX}{key}"),
                value.clone(),
            );
        }
        out
    }

    /// Decodes evidence produced by [`Self::to_annotations`].
    ///
    /// Returns `None` when the annotation schema version is missing or
    /// incompatible, so callers never silently misinterpret a foreign schema.
    pub fn from_annotations(annotations: &Annotations) -> Option<Self> {
        let version = match annotations.get(ANNOTATION_EVIDENCE_VERSION) {
            Some(AnnotationValue::Int(value)) if *value == i64::from(EVIDENCE_SCHEMA_VERSION) => {
                *value
            }
            _ => return None,
        };
        debug_assert_eq!(version, i64::from(EVIDENCE_SCHEMA_VERSION));
        let rule = match annotations.get(ANNOTATION_RULE) {
            Some(AnnotationValue::Str(rule)) => rule.clone(),
            _ => "unknown".to_owned(),
        };
        let mut stats = BTreeMap::new();
        let mut thresholds = BTreeMap::new();
        for (key, value) in annotations {
            if let Some(name) = key.strip_prefix(ANNOTATION_EVIDENCE_STAT_PREFIX) {
                stats.insert(name.to_owned(), value.clone());
            } else if let Some(name) = key.strip_prefix(ANNOTATION_EVIDENCE_THRESHOLD_PREFIX) {
                thresholds.insert(name.to_owned(), value.clone());
            }
        }
        Some(Self {
            rule,
            stats,
            thresholds,
        })
    }

    /// Whether the decision was made with an incomplete/online profile.
    pub fn is_incomplete(&self) -> bool {
        matches!(
            self.stats.get("incomplete"),
            Some(AnnotationValue::Bool(true))
        )
    }

    /// Cascade tier recorded in the evidence, defaulting to `0`.
    pub fn tier(&self) -> i64 {
        match self.stats.get("tier") {
            Some(AnnotationValue::Int(value)) => *value,
            _ => 0,
        }
    }
}

/// View of one structural decision, used for explanation and calibration.
#[derive(Clone, Debug, PartialEq)]
pub struct StructureDecision {
    /// Kind of structure chosen for the block.
    pub kind: BlockKind,
    /// Origin of the structure.
    pub source: SourceKind,
    /// Confidence of the decision in `[0.0, 1.0]`.
    pub confidence: f64,
    /// Machine-readable evidence of the decision.
    pub evidence: Evidence,
}

impl StructureDecision {
    /// Builds a decision view from a block's annotations.
    ///
    /// Missing `confidence` defaults to `1.0` for [`SourceKind::Native`] and
    /// `0.0` otherwise; missing versioned evidence yields an `"unknown"` rule.
    pub fn from_block(block: &Block) -> Self {
        let confidence = annotation_confidence(&block.annotations, &block.source);
        let evidence = Evidence::from_annotations(&block.annotations)
            .unwrap_or_else(|| Evidence::new("unknown"));
        Self {
            kind: block.kind.clone(),
            source: block.source.clone(),
            confidence,
            evidence,
        }
    }

    /// Builds a decision view from a table chunk's annotations.
    pub fn from_chunk(chunk: &TableChunk) -> Self {
        let kind = BlockKind::Table {
            header: chunk.header.clone(),
            rows: chunk.rows.clone(),
            align: chunk.align.clone(),
        };
        let confidence = annotation_confidence(&chunk.annotations, &chunk.source);
        let evidence = Evidence::from_annotations(&chunk.annotations)
            .unwrap_or_else(|| Evidence::new("unknown"));
        Self {
            kind,
            source: chunk.source.clone(),
            confidence,
            evidence,
        }
    }
}

fn annotation_confidence(annotations: &Annotations, source: &SourceKind) -> f64 {
    match annotations.get(ANNOTATION_CONFIDENCE) {
        Some(AnnotationValue::Float(value)) => *value,
        _ => match source {
            SourceKind::Native => 1.0,
            _ => 0.0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Align, Span};

    #[test]
    fn evidence_roundtrips_through_annotations_deterministically() {
        let evidence = Evidence::new("table_consistent")
            .with_stat("columns", AnnotationValue::Int(3))
            .with_stat("rows", AnnotationValue::Int(4))
            .with_threshold("accept", AnnotationValue::Float(0.72))
            .with_cascade(1, false);
        let annotations = evidence.to_annotations();
        assert_eq!(
            annotations.get(ANNOTATION_EVIDENCE_VERSION),
            Some(&AnnotationValue::Int(1))
        );
        assert_eq!(
            annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str("table_consistent".into()))
        );
        assert_eq!(
            Evidence::from_annotations(&annotations),
            Some(evidence.clone())
        );
        assert_eq!(annotations, evidence.to_annotations());
    }

    #[test]
    fn incompatible_evidence_version_is_rejected() {
        let mut annotations = Annotations::new();
        annotations.insert(
            ANNOTATION_EVIDENCE_VERSION.to_owned(),
            AnnotationValue::Int(i64::from(EVIDENCE_SCHEMA_VERSION) + 1),
        );
        assert_eq!(Evidence::from_annotations(&annotations), None);
        assert_eq!(Evidence::from_annotations(&Annotations::new()), None);
    }

    #[test]
    fn decision_views_cover_blocks_and_chunks() {
        let evidence = Evidence::new("heading_numbering").with_cascade(1, true);
        let mut annotations = evidence.to_annotations();
        annotations.insert(
            ANNOTATION_CONFIDENCE.to_owned(),
            AnnotationValue::Float(0.9),
        );
        let block = Block::with_annotations(
            BlockKind::Heading {
                level: 2,
                spans: vec![Span::Text("Title".into())],
            },
            SourceKind::Detected,
            annotations.clone(),
        );
        let decision = StructureDecision::from_block(&block);
        assert_eq!(decision.confidence, 0.9);
        assert_eq!(decision.evidence, evidence);
        assert!(decision.evidence.is_incomplete());
        assert_eq!(decision.evidence.tier(), 1);

        let chunk = TableChunk {
            table_id: 0,
            source: SourceKind::Native,
            header: vec![Span::Text("a".into())],
            rows: vec![vec![Span::Text("1".into())]],
            align: vec![Align::None],
            is_first: true,
            is_last: true,
            annotations,
        };
        let decision = StructureDecision::from_chunk(&chunk);
        assert_eq!(decision.confidence, 0.9);
        assert!(matches!(decision.kind, BlockKind::Table { .. }));

        let native = Block::new(BlockKind::Rule, SourceKind::Native);
        assert_eq!(StructureDecision::from_block(&native).confidence, 1.0);
        assert_eq!(
            StructureDecision::from_block(&native).evidence.rule,
            "unknown"
        );
    }
}
