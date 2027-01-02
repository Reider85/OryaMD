//! Streaming structure heuristics for OryaMD.
//!
//! [`analyze`] applies the MVP tier 0/1 detectors (tables, lists, headings) to
//! raw paragraph blocks while preserving event order, content characters and
//! the table chunk protocol. The detectors use only a bounded lookahead
//! window and never collect the whole document.
//!
//! MVP scope: tier 0/1 rules with local-window statistics only. Paragraphs
//! with nested inline spans are passed through unchanged, continuation lines
//! are not glued to list items, and `DocProfile` plus confidence merging are
//! ALPHA features that are intentionally absent here.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod coordinator;
mod heading;
mod list;
mod rules;
mod table;
mod window;

use oryamd_core::{DetectCfg, IrStream};

pub use coordinator::Analyzer;

/// Applies the MVP structure detectors to an IR event stream.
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
/// the original markup in annotations. The result is deterministic and does
/// not depend on the pipeline thread count.
pub fn analyze(input: IrStream, cfg: &DetectCfg) -> IrStream {
    Box::new(Analyzer::new(input, cfg.clone()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "oryamd-detect");
    }
}
