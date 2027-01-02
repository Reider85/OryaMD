//! Cascade of cheap, profile-aware and coordinate-based structure heuristics.
//!
//! Tier 0 runs `memchr`/length/marker filters on each candidate line. Tier 1
//! evaluates column consistency and adjusts confidence using [`DocProfile`]
//! statistics (or local-window evidence when the profile is incomplete). When
//! confidence reaches the sensitivity threshold, the cascade exits early and
//! tier 2 is not invoked. Tier 2 clusters X-coordinates for coordinate-bearing
//! formats (PDF in BETA) and is not used for txt/csv/html.
//!
//! All counters and decisions are deterministic and independent of `--threads`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use oryamd_core::{
    Align, AnnotationValue, BlockKind, Delimiter, DetectCfg, Evidence, SourceKind, Span,
    StructureDecision, TableSensitivity, MAX_X_CLUSTERS, TABLE_CHUNK_MAX_ROWS,
};

use crate::heading;
use crate::list;
use crate::rules::{thresholds_for, CascadeThresholds, RULE_TABLE_CONSISTENT};
use crate::table;
use crate::xcluster::{cluster_x_grid, PositionedWord, XGrid};

/// Snapshot of tier invocations during one analysis run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CascadeStats {
    /// Number of tier-0 cheap filter evaluations.
    pub tier0: u64,
    /// Number of tier-1 profile/window evaluations.
    pub tier1: u64,
    /// Number of tier-2 X-grid evaluations.
    pub tier2: u64,
    /// Number of confident tier-1 decisions that skipped tier 2.
    pub early_exit: u64,
    /// Number of decisions made with an incomplete/online profile.
    pub incomplete: u64,
}

/// Atomic counters backing [`CascadeStats`], shareable across streaming stages.
#[derive(Debug, Default)]
pub struct CascadeCounters {
    tier0: AtomicU64,
    tier1: AtomicU64,
    tier2: AtomicU64,
    early_exit: AtomicU64,
    incomplete: AtomicU64,
}

impl CascadeCounters {
    /// Returns a deterministic snapshot of all counters.
    pub fn snapshot(&self) -> CascadeStats {
        CascadeStats {
            tier0: self.tier0.load(Ordering::Relaxed),
            tier1: self.tier1.load(Ordering::Relaxed),
            tier2: self.tier2.load(Ordering::Relaxed),
            early_exit: self.early_exit.load(Ordering::Relaxed),
            incomplete: self.incomplete.load(Ordering::Relaxed),
        }
    }

    fn bump(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// State shared by all detectors of one `analyze` call.
pub(crate) struct Cascade {
    cfg: DetectCfg,
    thresholds: CascadeThresholds,
    counters: Arc<CascadeCounters>,
}

impl Cascade {
    pub(crate) fn new(cfg: DetectCfg, counters: Arc<CascadeCounters>) -> Self {
        let thresholds = thresholds_for(cfg.table_sensitivity);
        Self {
            cfg,
            thresholds,
            counters,
        }
    }

    pub(crate) fn counters(&self) -> &Arc<CascadeCounters> {
        &self.counters
    }

    pub(crate) fn thresholds(&self) -> CascadeThresholds {
        self.thresholds
    }

    pub(crate) fn cfg(&self) -> &DetectCfg {
        &self.cfg
    }

    /// Tier 0: cheap filters deciding whether a line can start a structure.
    pub(crate) fn tier0_line(&self, line: &str) -> bool {
        CascadeCounters::bump(&self.counters.tier0);
        table::is_table_candidate(line) || list::is_marker_line(line) || heading::is_candidate(line)
    }

    /// Tier 0: cheap filter for a delimiter-separated table candidate line.
    pub(crate) fn tier0_table(&self, line: &str) -> bool {
        CascadeCounters::bump(&self.counters.tier0);
        table::is_table_candidate(line)
    }

    /// Tier 1: adjusts a local-window confidence with profile statistics.
    ///
    /// The adjustment is never negative so that the default `Normal` cascade
    /// preserves every MVP-accepted table. A complete profile with a dominant,
    /// consistent delimiter grants a bonus; an incomplete profile relies on
    /// local windows only and sets `incomplete = true` in the evidence.
    pub(crate) fn tier1_table_evidence(
        &self,
        delimiter: u8,
        base_confidence: f64,
        rule: &str,
        columns: usize,
        rows: usize,
    ) -> (f64, Evidence) {
        CascadeCounters::bump(&self.counters.tier1);
        let profile = self.cfg.profile.as_ref();
        let incomplete = profile.map_or(true, |value| !value.complete);
        if incomplete {
            CascadeCounters::bump(&self.counters.incomplete);
        }
        let mut evidence = Evidence::new(rule)
            .with_stat(
                "delimiter",
                AnnotationValue::Str(String::from(delimiter as char)),
            )
            .with_stat("columns", AnnotationValue::Int(columns as i64))
            .with_stat("rows", AnnotationValue::Int(rows as i64))
            .with_stat("base_confidence", AnnotationValue::Float(base_confidence))
            .with_threshold("accept", AnnotationValue::Float(self.thresholds.accept))
            .with_threshold(
                "min_rows",
                AnnotationValue::Int(self.thresholds.min_rows as i64),
            )
            .with_threshold(
                "sensitivity",
                AnnotationValue::Str(sensitivity_name(self.cfg.table_sensitivity).to_owned()),
            )
            .with_cascade(1, incomplete);

        let bonus = match profile.filter(|value| value.complete) {
            Some(profile) => {
                let index = match delimiter {
                    b'|' => Delimiter::Pipe.index(),
                    b'\t' => Delimiter::Tab.index(),
                    b';' => Delimiter::Semicolon.index(),
                    _ => Delimiter::Pipe.index(),
                };
                let consistency = profile.delimiter.consistency;
                let dominant = profile
                    .delimiter
                    .dominant
                    .is_some_and(|value| value.index() == index);
                evidence = evidence
                    .with_stat("profile_consistency", AnnotationValue::Float(consistency))
                    .with_stat("dominant_delimiter", AnnotationValue::Bool(dominant));
                if dominant && consistency >= 0.70 {
                    0.06
                } else if dominant && consistency >= 0.30 {
                    0.02
                } else {
                    0.0
                }
            }
            None => 0.0,
        };
        let confidence = (base_confidence + bonus).min(0.99);
        (confidence, evidence)
    }

    pub(crate) fn early_exit(&self) {
        CascadeCounters::bump(&self.counters.early_exit);
    }

    /// Tier 1 evidence for list/heading rules that do not use table thresholds.
    pub(crate) fn tier1_misc_evidence(&self, rule: &str, min_confidence: f64) -> Evidence {
        CascadeCounters::bump(&self.counters.tier1);
        let incomplete = self
            .cfg
            .profile
            .as_ref()
            .map_or(true, |value| !value.complete);
        if incomplete {
            CascadeCounters::bump(&self.counters.incomplete);
        }
        Evidence::new(rule)
            .with_threshold("accept", AnnotationValue::Float(min_confidence))
            .with_cascade(1, incomplete)
    }

    /// Tier 1 quick confidence for coordinate-bearing input.
    fn tier1_coordinate_confidence(&self, words: &[PositionedWord<'_>]) -> (f64, Evidence) {
        CascadeCounters::bump(&self.counters.tier1);
        let incomplete = self
            .cfg
            .profile
            .as_ref()
            .map_or(true, |value| !value.complete);
        if incomplete {
            CascadeCounters::bump(&self.counters.incomplete);
        }
        let mut rows = BTreeMap::new();
        let mut columns = BTreeMap::new();
        for word in words {
            rows.insert(word.y, ());
            columns.insert(word.x, ());
        }
        let row_count = rows.len();
        let column_count = columns.len();
        let bonus = match self.cfg.profile.as_ref().filter(|value| value.complete) {
            Some(profile) if profile.delimiter.consistency >= 0.70 => 0.06,
            Some(profile) if profile.delimiter.consistency >= 0.30 => 0.02,
            _ => 0.0,
        };
        let base = (0.72 + 0.01 * (row_count.saturating_sub(3).min(20)) as f64).min(0.99);
        let confidence = (base + bonus).min(0.99);
        let evidence = Evidence::new(RULE_TABLE_CONSISTENT)
            .with_stat("rows", AnnotationValue::Int(row_count as i64))
            .with_stat("columns", AnnotationValue::Int(column_count as i64))
            .with_stat("base_confidence", AnnotationValue::Float(base))
            .with_threshold("accept", AnnotationValue::Float(self.thresholds.accept))
            .with_threshold(
                "min_rows",
                AnnotationValue::Int(self.thresholds.min_rows as i64),
            )
            .with_threshold(
                "sensitivity",
                AnnotationValue::Str(sensitivity_name(self.cfg.table_sensitivity).to_owned()),
            )
            .with_cascade(1, incomplete);
        (confidence, evidence)
    }

    /// Tier 2: X-coordinate clustering, bypassed when tier 1 is confident.
    fn tier2_x_grid(&self, words: &[PositionedWord<'_>]) -> Option<(XGrid, Evidence)> {
        CascadeCounters::bump(&self.counters.tier2);
        let grid = cluster_x_grid(
            words,
            self.thresholds.x_min_rows,
            self.thresholds.x_min_columns,
        )?;
        let incomplete = self
            .cfg
            .profile
            .as_ref()
            .map_or(true, |value| !value.complete);
        if incomplete {
            CascadeCounters::bump(&self.counters.incomplete);
        }
        let evidence = grid
            .evidence
            .clone()
            .with_stat("complete_grid", AnnotationValue::Bool(true))
            .with_threshold("accept", AnnotationValue::Float(self.thresholds.accept))
            .with_threshold(
                "sensitivity",
                AnnotationValue::Str(sensitivity_name(self.cfg.table_sensitivity).to_owned()),
            )
            .with_cascade(2, incomplete);
        Some((grid, evidence))
    }
}

fn sensitivity_name(sensitivity: TableSensitivity) -> &'static str {
    match sensitivity {
        TableSensitivity::Low => "low",
        TableSensitivity::Normal => "normal",
        TableSensitivity::High => "high",
    }
}

/// Runs the tier 0 → tier 1 → tier 2 cascade on coordinate-bearing words.
///
/// Intended for PDF/DOC decoders where glyph coordinates are available; txt,
/// csv and html have no coordinates and use [`crate::analyze`] instead. The
/// returned [`CascadeStats`] makes tier ordering and early exit observable.
pub fn analyze_coordinates(
    words: &[PositionedWord<'_>],
    cfg: &DetectCfg,
) -> (Option<StructureDecision>, CascadeStats) {
    let counters = Arc::new(CascadeCounters::default());
    let cascade = Cascade::new(cfg.clone(), Arc::clone(&counters));
    let decision = cascade_coordinate_decision(&cascade, words);
    (decision, counters.snapshot())
}

fn cascade_coordinate_decision(
    cascade: &Cascade,
    words: &[PositionedWord<'_>],
) -> Option<StructureDecision> {
    // Tier 0: a coordinate table needs at least 2 rows and 2 distinct columns.
    cascade.counters().tier0.fetch_add(1, Ordering::Relaxed);
    let distinct_rows = words
        .iter()
        .map(|word| (word.y, ()))
        .collect::<BTreeMap<_, _>>()
        .len();
    let distinct_columns = words
        .iter()
        .map(|word| (word.x, ()))
        .collect::<BTreeMap<_, _>>()
        .len();
    if distinct_rows < 2 || distinct_columns < 2 || words.len() < 4 {
        return None;
    }

    // Tier 1: quick row/column rhythm with profile-aware confidence.
    let (confidence, evidence) = cascade.tier1_coordinate_confidence(words);
    if confidence >= cascade.thresholds().accept {
        cascade.early_exit();
        return Some(StructureDecision {
            kind: reconstruct_table(words, None),
            source: SourceKind::Detected,
            confidence,
            evidence,
        });
    }

    // Tier 2: X-clustering on the surviving candidate only.
    let (grid, evidence) = cascade.tier2_x_grid(words)?;
    Some(StructureDecision {
        kind: reconstruct_table(words, Some(&grid)),
        source: SourceKind::Detected,
        confidence: grid.confidence,
        evidence,
    })
}

fn reconstruct_table(words: &[PositionedWord<'_>], grid: Option<&XGrid>) -> BlockKind {
    let mut sorted: Vec<PositionedWord<'_>> = words.to_vec();
    sorted.sort_by_key(|word| (word.y, word.x, word.text));
    let distinct_x: Vec<u32> = sorted
        .iter()
        .map(|word| word.x)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let columns = grid
        .map_or(distinct_x.len(), |grid| grid.clusters.len())
        .clamp(1, MAX_X_CLUSTERS);
    let mut rows: BTreeMap<u32, Vec<Span>> = BTreeMap::new();
    for word in sorted {
        let column = match grid {
            Some(grid) => grid
                .clusters
                .iter()
                .enumerate()
                .min_by_key(|(_, cluster)| word.x.abs_diff(cluster.x))
                .map_or(0, |(index, _)| index),
            None => distinct_x.binary_search(&word.x).unwrap_or(0),
        }
        .min(columns.saturating_sub(1));
        let row = rows
            .entry(word.y)
            .or_insert_with(|| vec![Span::Text(String::new()); columns]);
        let cell = match &mut row[column] {
            Span::Text(text) => text,
            _ => unreachable!("constructed text spans only"),
        };
        if !cell.is_empty() {
            cell.push(' ');
        }
        cell.push_str(word.text);
    }
    let mut ordered = rows
        .into_values()
        .take(TABLE_CHUNK_MAX_ROWS)
        .collect::<Vec<_>>();
    let header = if ordered.is_empty() {
        Vec::new()
    } else {
        ordered.remove(0)
    };
    BlockKind::Table {
        header,
        rows: ordered,
        align: vec![Align::None; columns],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::RULE_TABLE_SEPARATOR;
    use oryamd_core::DelimiterRhythm;

    fn profile_with_consistency(consistency: f64) -> Arc<oryamd_core::DocProfile> {
        let mut profile = oryamd_core::DocProfile::scan(
            &mut oryamd_core::ByteSource::from_cursor(b"a|b|c\nd|e|f\n".to_vec()),
            oryamd_core::FileFormat::Txt,
            &oryamd_core::DecodeCfg::default(),
        )
        .expect("scan");
        profile.delimiter = DelimiterRhythm {
            line_counts: [2, 0, 0],
            consistent_counts: [2, 0, 0],
            count_histograms: profile.delimiter.count_histograms,
            dominant: Some(Delimiter::Pipe),
            consistency,
            stable_runs: [1, 0, 0],
        };
        Arc::new(profile)
    }

    fn words(rows: &[&[(&'static str, u32)]]) -> Vec<PositionedWord<'static>> {
        rows.iter()
            .enumerate()
            .flat_map(|(row, items)| {
                items.iter().map(move |&(text, x)| PositionedWord {
                    x,
                    y: row as u32 * 20,
                    width: 8,
                    text,
                })
            })
            .collect()
    }

    #[test]
    fn thresholds_follow_the_documented_sensitivity_table() {
        assert_eq!(thresholds_for(TableSensitivity::Low).accept, 0.85);
        assert_eq!(thresholds_for(TableSensitivity::Normal).accept, 0.72);
        assert_eq!(thresholds_for(TableSensitivity::High).accept, 0.60);
        assert_eq!(thresholds_for(TableSensitivity::High).min_rows, 2);
        assert_eq!(thresholds_for(TableSensitivity::Normal).x_min_columns, 3);
    }

    #[test]
    fn tier1_bonus_depends_on_complete_profile_and_is_non_negative() {
        let cfg = DetectCfg::default();
        let cascade = Cascade::new(cfg.clone(), Arc::new(CascadeCounters::default()));
        let (plain, evidence) = cascade.tier1_table_evidence(b'|', 0.72, "table_consistent", 3, 3);
        assert_eq!(plain, 0.72);
        assert!(evidence.is_incomplete());
        assert_eq!(evidence.tier(), 1);

        let cfg_strong = DetectCfg {
            profile: Some(profile_with_consistency(0.9)),
            ..cfg
        };
        let cascade = Cascade::new(cfg_strong, Arc::new(CascadeCounters::default()));
        let (boosted, evidence) =
            cascade.tier1_table_evidence(b'|', 0.72, "table_consistent", 3, 3);
        assert!((boosted - 0.78).abs() < 1e-9);
        assert!(!evidence.is_incomplete());
        assert_eq!(
            evidence.stats.get("profile_consistency"),
            Some(&AnnotationValue::Float(0.9))
        );

        let cfg_partial = DetectCfg {
            profile: Some({
                let mut profile = (*profile_with_consistency(0.9)).clone();
                profile.complete = false;
                Arc::new(profile)
            }),
            ..DetectCfg::default()
        };
        let cascade = Cascade::new(cfg_partial, Arc::new(CascadeCounters::default()));
        let (local, evidence) = cascade.tier1_table_evidence(b'|', 0.72, "table_consistent", 3, 3);
        assert_eq!(local, 0.72);
        assert!(evidence.is_incomplete());
    }

    #[test]
    fn one_disputed_case_is_accepted_or_rejected_by_sensitivity() {
        // Three rows of consistent pipe data: 0.72 local + 0.06 complete profile = 0.78.
        let lines = vec![
            "Name|Age|City".to_owned(),
            "Alice|30|NY".to_owned(),
            "Bob|25|LA".to_owned(),
        ];
        let profile = Some(profile_with_consistency(0.95));
        for (sensitivity, accepted) in [
            (TableSensitivity::Low, false),
            (TableSensitivity::Normal, true),
            (TableSensitivity::High, true),
        ] {
            let cfg = DetectCfg {
                profile: profile.clone(),
                table_sensitivity: sensitivity,
                ..DetectCfg::default()
            };
            let cascade = Cascade::new(cfg, Arc::new(CascadeCounters::default()));
            let found = table::Session::start(&lines, 4096, 1024 * 1024, &mut 0, &cascade);
            assert_eq!(found.is_some(), accepted, "sensitivity {sensitivity:?}");
        }

        // Two rows: only `High` lowers `min_rows` to 2 and the accept threshold.
        let short = vec!["Name|Age|City".to_owned(), "Alice|30|NY".to_owned()];
        for (sensitivity, accepted) in [
            (TableSensitivity::Low, false),
            (TableSensitivity::Normal, false),
            (TableSensitivity::High, true),
        ] {
            let cfg = DetectCfg {
                table_sensitivity: sensitivity,
                ..DetectCfg::default()
            };
            let cascade = Cascade::new(cfg, Arc::new(CascadeCounters::default()));
            let found = table::Session::start(&short, 4096, 1024 * 1024, &mut 0, &cascade);
            assert_eq!(found.is_some(), accepted, "short row case {sensitivity:?}");
        }
    }

    #[test]
    fn coordinate_cascade_exits_early_without_tier2_and_uses_tier2_when_needed() {
        let dense = words(&[
            &[("a", 10), ("b", 60), ("c", 110)],
            &[("d", 10), ("e", 60), ("f", 110)],
            &[("g", 10), ("h", 60), ("i", 110)],
            &[("j", 10), ("k", 60), ("l", 110)],
            &[("m", 10), ("n", 60), ("o", 110)],
            &[("p", 10), ("q", 60), ("r", 110)],
        ]);
        let cfg = DetectCfg {
            profile: Some(profile_with_consistency(0.95)),
            ..DetectCfg::default()
        };
        let (decision, stats) = analyze_coordinates(&dense, &cfg);
        let decision = decision.expect("confident coordinate table");
        assert!(decision.confidence >= 0.72);
        assert_eq!(decision.evidence.tier(), 1);
        assert_eq!(stats.tier2, 0, "early exit must skip tier 2");
        assert_eq!(stats.early_exit, 1);

        // Sparse/noisy grid gets a weak tier-1 score and reaches tier 2.
        let sparse = words(&[
            &[("a", 10), ("b", 60), ("c", 110)],
            &[("d", 10), ("e", 60), ("f", 110)],
            &[("g", 10), ("h", 60), ("i", 110)],
        ]);
        let cfg_low = DetectCfg {
            profile: Some(profile_with_consistency(0.95)),
            table_sensitivity: TableSensitivity::Low,
            ..DetectCfg::default()
        };
        let (_, stats) = analyze_coordinates(&sparse, &cfg_low);
        assert_eq!(stats.tier2, 1);
        assert_eq!(stats.early_exit, 0);
    }

    #[test]
    fn counters_and_evidence_are_deterministic() {
        let input = vec![
            "Name | Age | City".to_owned(),
            "--- | --- | ---".to_owned(),
            "Alice | 30 | NY".to_owned(),
            "Bob | 25 | LA".to_owned(),
        ];
        let cfg = DetectCfg {
            profile: Some(profile_with_consistency(0.95)),
            ..DetectCfg::default()
        };
        let mut first = (Vec::new(), CascadeStats::default());
        let mut second = (Vec::new(), CascadeStats::default());
        for out in [&mut first, &mut second] {
            let counters = Arc::new(CascadeCounters::default());
            let cascade = Cascade::new(cfg.clone(), Arc::clone(&counters));
            let (session, _) =
                table::Session::start(&input, 4096, 1024 * 1024, &mut 0, &cascade).expect("table");
            out.0.extend(session.finish());
            out.1 = counters.snapshot();
        }
        assert_eq!(first, second);
        assert!(matches!(
            &first.0[0],
            oryamd_core::IrEvent::TableChunk(chunk)
                if Evidence::from_annotations(&chunk.annotations).is_some()
        ));
    }

    #[test]
    fn evidence_rule_names_are_stable() {
        assert_eq!(RULE_TABLE_SEPARATOR, "table_separator");
        assert_eq!(RULE_TABLE_CONSISTENT, "table_consistent");
    }
}
