//! Streaming structure heuristics for OryaMD.
//!
//! [`analyze`] applies the tier 0 → tier 1 cascade of tables, lists and
//! headings to raw paragraph blocks while preserving event order, content
//! characters and the table chunk protocol. The detectors use only a bounded
//! lookahead window plus an optional constant-size [`oryamd_core::DocProfile`].
//!
//! Tier 2 X-coordinate clustering ([`analyze_coordinates`], [`cluster_x_grid`])
//! is exposed for coordinate-bearing formats (PDF in BETA); txt/csv/html have
//! no coordinates, so tier 2 is not invoked for them. Confidence merging and
//! continuation-line gluing belong to the following ALPHA prompts.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod cascade;
mod coordinator;
mod heading;
mod list;
mod rules;
mod table;
mod window;
mod xcluster;

use std::sync::Arc;

use oryamd_core::{DetectCfg, IrStream};

pub use cascade::{analyze_coordinates, CascadeCounters, CascadeStats};
pub use coordinator::Analyzer;
pub use xcluster::{cluster_x_grid, PositionedWord, XGrid};

/// Applies the tier 0/1 cascade to an IR event stream.
///
/// In [`oryamd_core::DetectMode::Off`] every event passes through unchanged
/// (errors are still propagated). In [`oryamd_core::DetectMode::Auto`] only
/// `Raw` paragraphs are analyzed; native blocks and table chunks are left
/// untouched. In [`oryamd_core::DetectMode::Force`] `Raw` and `Native`
/// paragraphs are analyzed, while already detected blocks and table chunks
/// keep their structure. Both modes leave paragraphs with nested inline spans
/// as they are so that no inline markup is lost.
///
/// Detected tables, lists and headings are tagged with
/// [`oryamd_core::SourceKind::Detected`] and carry `confidence`, `rule` and
/// versioned machine-readable evidence in annotations. Thresholds follow
/// [`oryamd_core::TableSensitivity`] from `cfg`; an early exit skips tier 2
/// whenever confidence reaches the threshold. The result is deterministic and
/// does not depend on the pipeline thread count.
pub fn analyze(input: IrStream, cfg: &DetectCfg) -> IrStream {
    analyze_with_stats(input, cfg).0
}

/// Same as [`analyze`], also returning live tier counters for diagnostics.
///
/// The counter snapshot is deterministic for a given input and configuration
/// and can be inspected after the returned stream has been fully consumed.
pub fn analyze_with_stats(input: IrStream, cfg: &DetectCfg) -> (IrStream, Arc<CascadeCounters>) {
    let counters = Arc::new(CascadeCounters::default());
    let stream = Box::new(Analyzer::new(input, cfg.clone(), Arc::clone(&counters)));
    (stream, counters)
}

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "oryamd-detect");
    }
}
