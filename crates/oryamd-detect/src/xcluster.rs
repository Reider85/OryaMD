//! Tier-2 X-coordinate clustering for coordinate-bearing formats (PDF in BETA).
//!
//! Words are sorted deterministically by `(y, x, text)`, grouped into bounded
//! X clusters using one third of the median inter-column gap as tolerance
//! (strictly below the gap so adjacent columns never merge), and checked for
//! at least `min_rows` rows sharing the same leading column grid. No word text
//! is retained in [`XGrid`]; only the numeric grid and [`Evidence`] are stored.
//! On txt/csv/html there are no coordinates, so this tier is never invoked.

use std::collections::BTreeMap;

use oryamd_core::{AnnotationValue, Evidence, XCluster, CLUSTER_TOLERANCE, MAX_X_CLUSTERS};

/// A word with page coordinates; text is borrowed and never copied into the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionedWord<'a> {
    /// Left edge in coordinate units.
    pub x: u32,
    /// Vertical position in coordinate units.
    pub y: u32,
    /// Box width in coordinate units.
    pub width: u32,
    /// Word text, used for deterministic tie-breaking and grid reconstruction.
    pub text: &'a str,
}

/// Result of tier-2 X-clustering.
#[derive(Clone, Debug, PartialEq)]
pub struct XGrid {
    /// Bounded, X-sorted coordinate clusters.
    pub clusters: Vec<XCluster>,
    /// Number of rows sharing the same leading column grid.
    pub rows: usize,
    /// Tolerance derived from the median X gap.
    pub tolerance: u32,
    /// Deterministic confidence in `[0.0, 1.0]`.
    pub confidence: f64,
    /// Machine-readable decision evidence.
    pub evidence: Evidence,
}

/// Clusters `words` by X and detects a recurring column grid.
///
/// Returns `None` when fewer than `min_rows` rows share at least `min_columns`
/// leading clusters, or when no consistent grid exists. The number of
/// clusters is capped at [`MAX_X_CLUSTERS`] and traversal is fully ordered.
pub fn cluster_x_grid(
    words: &[PositionedWord<'_>],
    min_rows: usize,
    min_columns: usize,
) -> Option<XGrid> {
    if words.is_empty() || min_rows == 0 || min_columns == 0 {
        return None;
    }
    let mut sorted: Vec<PositionedWord<'_>> = words.to_vec();
    sorted.sort_by_key(|word| (word.y, word.x, word.text));

    let tolerance = median_gap(&sorted);
    let mut clusters: Vec<XCluster> = Vec::with_capacity(MAX_X_CLUSTERS);
    // Row -> ordered cluster indices; BTreeMap keeps rows in Y order.
    let mut rows: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    // Rightmost start X seen in each cluster, so the tolerance is applied to
    // column starts rather than cumulative box widths.
    let mut last_x: Vec<u32> = Vec::with_capacity(MAX_X_CLUSTERS);
    for word in &sorted {
        let mut target = None;
        for (index, cluster) in clusters.iter().enumerate() {
            if word.x >= cluster.x && word.x <= last_x[index].saturating_add(tolerance) {
                target = Some(index);
                break;
            }
        }
        let index = match target {
            Some(index) => index,
            None if clusters.len() < MAX_X_CLUSTERS => {
                let index = clusters.partition_point(|cluster| cluster.x < word.x);
                clusters.insert(
                    index,
                    XCluster {
                        x: word.x,
                        width: word.width,
                        lines: 0,
                    },
                );
                last_x.insert(index, word.x);
                index
            }
            None => clusters
                .iter()
                .enumerate()
                .min_by_key(|(_, cluster)| word.x.abs_diff(cluster.x))
                .map_or(0, |(index, _)| index),
        };
        let cluster = &mut clusters[index];
        let end = word.x.saturating_add(word.width);
        cluster.width = cluster.width.max(end.saturating_sub(cluster.x));
        last_x[index] = last_x[index].max(word.x);
        let row = rows.entry(word.y).or_default();
        if !row.contains(&index) {
            row.push(index);
            cluster.lines = cluster.lines.saturating_add(1);
        }
    }

    let min_columns = min_columns.min(clusters.len());
    if clusters.len() < min_columns {
        return None;
    }
    let mut signatures: BTreeMap<Vec<usize>, usize> = BTreeMap::new();
    for row in rows.values() {
        if row.len() >= min_columns {
            let mut signature = row[..min_columns].to_vec();
            signature.sort_unstable();
            *signatures.entry(signature).or_insert(0) += 1;
        }
    }
    let (signature, matching_rows) =
        signatures
            .into_iter()
            .max_by(|(left, left_count), (right, right_count)| {
                left_count
                    .cmp(right_count)
                    .then_with(|| right.len().cmp(&left.len()))
                    .then_with(|| right.cmp(left))
            })?;
    if matching_rows < min_rows || signature.len() < min_columns {
        return None;
    }

    let confidence = (0.72 + 0.02 * (matching_rows.saturating_sub(2).min(10)) as f64).min(0.99);
    let evidence = Evidence::new("table_x_grid")
        .with_stat("rows", AnnotationValue::Int(matching_rows as i64))
        .with_stat("columns", AnnotationValue::Int(clusters.len() as i64))
        .with_stat("grid_columns", AnnotationValue::Int(signature.len() as i64))
        .with_stat("tolerance", AnnotationValue::Int(i64::from(tolerance)))
        .with_threshold("min_rows", AnnotationValue::Int(min_rows as i64))
        .with_threshold("min_columns", AnnotationValue::Int(min_columns as i64));
    Some(XGrid {
        clusters,
        rows: matching_rows,
        tolerance,
        confidence,
        evidence,
    })
}

fn median_gap(words: &[PositionedWord<'_>]) -> u32 {
    let mut xs: Vec<u32> = words.iter().map(|word| word.x).collect();
    xs.sort_unstable();
    xs.dedup();
    if xs.len() < 2 {
        return CLUSTER_TOLERANCE;
    }
    let mut gaps: Vec<u32> = xs.windows(2).map(|pair| pair[1] - pair[0]).collect();
    gaps.sort_unstable();
    let median = gaps[gaps.len() / 2];
    (median / 3).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(rows: &[&[(&'static str, u32)]]) -> Vec<PositionedWord<'static>> {
        rows.iter()
            .enumerate()
            .flat_map(|(row, words)| {
                words.iter().map(move |&(text, x)| PositionedWord {
                    x,
                    y: row as u32 * 20,
                    width: 8,
                    text,
                })
            })
            .collect()
    }

    #[test]
    fn three_rows_with_same_grid_form_a_table() {
        let words = grid(&[
            &[("Name", 10), ("Age", 60), ("City", 110)],
            &[("Alice", 10), ("30", 60), ("NY", 110)],
            &[("Bob", 10), ("25", 60), ("LA", 110)],
        ]);
        let found = cluster_x_grid(&words, 3, 3).expect("grid");
        assert_eq!(found.rows, 3);
        assert_eq!(found.clusters.len(), 3);
        assert_eq!(found.clusters[0].x, 10);
        assert_eq!(found.clusters[1].x, 60);
        assert!(found.confidence >= 0.72);
        assert_eq!(found.evidence.rule, "table_x_grid");
    }

    #[test]
    fn noise_and_too_few_rows_are_rejected() {
        let short = grid(&[
            &[("a", 10), ("b", 60), ("c", 110)],
            &[("d", 10), ("e", 60), ("f", 110)],
        ]);
        assert!(cluster_x_grid(&short, 3, 3).is_none());

        let noise = grid(&[
            &[("a", 10), ("b", 60), ("c", 110)],
            &[("d", 300)],
            &[("e", 10), ("f", 60), ("g", 110)],
            &[("h", 500)],
        ]);
        assert!(cluster_x_grid(&noise, 3, 3).is_none());
        assert!(cluster_x_grid(&[], 3, 3).is_none());
    }

    #[test]
    fn clusters_are_bounded_and_deterministic() {
        let words = grid(&[
            &[("a", 10), ("b", 60), ("c", 110)],
            &[("d", 10), ("e", 60), ("f", 110)],
            &[("g", 10), ("h", 60), ("i", 110)],
        ]);
        let first = cluster_x_grid(&words, 3, 3).expect("grid");
        let reversed_source: Vec<_> = words.iter().rev().copied().collect();
        assert_eq!(cluster_x_grid(&reversed_source, 3, 3), Some(first.clone()));
        assert!(first.clusters.len() <= MAX_X_CLUSTERS);
    }
}
