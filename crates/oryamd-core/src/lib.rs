//! Core types and pipeline primitives for OryaMD.
//!
//! The crate owns the intermediate representation, conversion options, the
//! byte source abstraction and the error model shared by all other crates.

// `deny` instead of `forbid` leaves room for the single isolated
// `#[allow(unsafe_code)]` mmap helper introduced in E1-4; `forbid` cannot be
// overridden at a smaller scope.
#![deny(unsafe_code)]
#![warn(missing_docs)]

pub mod encoding;
pub mod error;
pub mod ir;
pub mod options;
pub mod pipeline;
pub mod profile;
pub mod recovery;
pub mod render;
pub mod source;
pub mod structure;

pub use encoding::{bom_encoding, resolve_encoding, Encoding, ENCODING_SAMPLE_MAX_BYTES};
pub use error::{
    ConfigError, DecodeError, FormatError, IoError, PipelineError, RenderError, Unsupported,
};
pub use ir::{
    Align, AnnotationValue, Annotations, Block, BlockKind, IrEvent, IrStream, ListItem, SourceKind,
    Span, TableChunk, TableChunkValidator, ANNOTATION_CONFIDENCE, ANNOTATION_HAS_HEADER,
    ANNOTATION_MERGED_CELLS, ANNOTATION_ORIGINAL_MARKER, ANNOTATION_RULE, ANNOTATION_SOURCE_SYNTAX,
};
pub use options::{
    ConvertOptions, DecodeCfg, DetectCfg, DetectMode, EncodingChoice, FileFormat, Format,
    OutputTarget, TableSensitivity,
};
pub use pipeline::{run_pipeline, PipelineHooks, PipelineStats};
pub use profile::{
    Delimiter, DelimiterRhythm, DocProfile, DocProfileBuilder, IndentProfile, IndentUnit, Marker,
    MarkerSet, SizeHistogram, WidthProfile, WordBox, XCluster, CLUSTER_TOLERANCE, DELIMITER_COUNT,
    MARKER_COUNT, MAX_DELIMITER_BUCKETS, MAX_FONT_BUCKETS, MAX_INDENT_DEPTH, MAX_WIDTH_BUCKETS,
    MAX_X_CLUSTERS, PROFILE_LINE_CAP_BYTES, PROFILE_MAX_SIZE_BYTES, PROFILE_VERSION,
};
pub use recovery::{bounded_fragment, recover_corrupt_block};
pub use render::{render, RenderStats, Renderer};
pub use source::{ByteSource, PeekRead};
pub use structure::{
    Evidence, StructureDecision, ANNOTATION_EVIDENCE_INCOMPLETE, ANNOTATION_EVIDENCE_STAT_PREFIX,
    ANNOTATION_EVIDENCE_THRESHOLD_PREFIX, ANNOTATION_EVIDENCE_TIER, ANNOTATION_EVIDENCE_VERSION,
    EVIDENCE_SCHEMA_VERSION,
};

/// Default size of a read buffer (4 MiB).
pub const BUFFER_DEFAULT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of bytes captured for format sniffing.
pub const HEAD_SNIFF_BYTES: usize = 512;
/// Maximum number of columns in a table.
pub const MAX_COLUMNS: usize = 512;
/// Maximum number of rows in one table chunk.
pub const TABLE_CHUNK_MAX_ROWS: usize = 4096;
/// Maximum amount of text bytes in one table chunk.
pub const TABLE_CHUNK_MAX_BYTES: usize = 1024 * 1024;
/// Maximum size of a paragraph buffer.
pub const PARAGRAPH_MAX_BYTES: usize = 1024 * 1024;

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "oryamd-core");
    }
}
