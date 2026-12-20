//! Intermediate representation types and streaming contracts.
//!
//! A decoder produces a lazily consumed [`IrStream`] of [`IrEvent`]s: every
//! [`IrEvent::Block`] carries one [`Block`], while large tables are emitted as
//! a contiguous sequence of [`TableChunk`]s instead of a single in-memory
//! [`BlockKind::Table`].
//!
//! [`TableChunkValidator`] enforces the chunk gluing protocol: chunks of one
//! table share a `table_id` and are not interrupted by other events, `is_first`
//! is set only on the first chunk and `is_last` only on the last one, `header`
//! and `align` repeat in every chunk and must be identical, and table ids are
//! assigned deterministically as `0, 1, 2, ...` in order of appearance.
//!
//! [`Block`], [`Span`], [`ListItem`], [`BlockKind`], [`TableChunk`] and
//! [`IrEvent`] are `Clone + Debug + PartialEq`; [`IrEvent`] and [`IrStream`]
//! are `Send`, so events can be handed between pipeline stages.

use std::collections::BTreeMap;

use crate::error::DecodeError;
use crate::MAX_COLUMNS;

/// Annotation key: original list or checkbox marker before normalization.
pub const ANNOTATION_ORIGINAL_MARKER: &str = "original_marker";
/// Annotation key: original punctuation replaced by Markdown markup.
pub const ANNOTATION_SOURCE_SYNTAX: &str = "source_syntax";
/// Annotation key: detector confidence in `[0.0, 1.0]`.
pub const ANNOTATION_CONFIDENCE: &str = "confidence";
/// Annotation key: name of the detector rule.
pub const ANNOTATION_RULE: &str = "rule";
/// Annotation key: whether a table header was recognized.
pub const ANNOTATION_HAS_HEADER: &str = "has_header";
/// Annotation key: merged cell records `{row, col, rowspan, colspan}`.
pub const ANNOTATION_MERGED_CELLS: &str = "merged_cells";

/// Origin of a block or of its structural markup.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceKind {
    /// Structure came from the source document itself.
    Native,
    /// Structure was inferred by a heuristic detector.
    Detected,
    /// Content came from the source without structural interpretation.
    Raw,
}

/// Column alignment in a table.
#[derive(Clone, Debug, PartialEq)]
pub enum Align {
    /// No alignment specified.
    None,
    /// Left alignment.
    Left,
    /// Center alignment.
    Center,
    /// Right alignment.
    Right,
}

/// Inline content of a block.
#[derive(Clone, Debug, PartialEq)]
pub enum Span {
    /// Plain text.
    Text(String),
    /// Bold text.
    Bold(Vec<Span>),
    /// Italic text.
    Italic(Vec<Span>),
    /// Inline code.
    Code(String),
    /// Hyperlink with nested inline content.
    Link {
        /// Link target, stored verbatim.
        href: String,
        /// Inline content of the link.
        spans: Vec<Span>,
    },
}

/// Typed value stored in block annotations.
#[derive(Clone, Debug, PartialEq)]
pub enum AnnotationValue {
    /// Boolean value.
    Bool(bool),
    /// Integer value.
    Int(i64),
    /// Floating-point value.
    Float(f64),
    /// String value.
    Str(String),
    /// Ordered list of values.
    List(Vec<AnnotationValue>),
}

/// Deterministically ordered block annotations.
pub type Annotations = BTreeMap<String, AnnotationValue>;

/// One item of a list block.
#[derive(Clone, Debug, PartialEq)]
pub struct ListItem {
    /// Nesting depth, zero for top-level items.
    pub depth: u8,
    /// Task state: `None` for a plain item, `Some(true/false)` for a checkbox.
    pub task: Option<bool>,
    /// Nested blocks of this item.
    pub blocks: Vec<Block>,
}

/// A document block with a source tag and sidecar annotations.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Content of the block.
    pub kind: BlockKind,
    /// Where the block's structure came from.
    pub source: SourceKind,
    /// Sidecar metadata that does not change the block kind.
    pub annotations: Annotations,
}

/// Content variants of a [`Block`].
#[derive(Clone, Debug, PartialEq)]
pub enum BlockKind {
    /// Heading with a 1-based level.
    Heading {
        /// Heading level; the renderer clamps it into `1..=6`.
        level: u8,
        /// Inline content.
        spans: Vec<Span>,
    },
    /// Paragraph of inline content.
    Paragraph {
        /// Inline content.
        spans: Vec<Span>,
    },
    /// Complete in-memory table.
    Table {
        /// Header cells.
        header: Vec<Span>,
        /// Data rows.
        rows: Vec<Vec<Span>>,
        /// Per-column alignment.
        align: Vec<Align>,
    },
    /// Ordered or unordered list.
    List {
        /// `true` for an ordered list.
        ordered: bool,
        /// First number of an ordered list.
        start: u32,
        /// List items in document order.
        items: Vec<ListItem>,
    },
    /// Fenced code block.
    CodeBlock {
        /// Optional language tag.
        lang: Option<String>,
        /// Code text with LF line endings.
        text: String,
    },
    /// Quoted nested blocks.
    Quote {
        /// Blocks inside the quote.
        blocks: Vec<Block>,
    },
    /// Horizontal rule.
    Rule,
    /// Image with a source and alternative text.
    Image {
        /// Image source, stored verbatim.
        src: String,
        /// Alternative text.
        alt: String,
    },
    /// Unrecognized content preserved verbatim.
    Unknown {
        /// Original text, never dropped.
        raw: String,
        /// Optional detector hint; not emitted by the renderer.
        hint: Option<String>,
    },
}

/// One streamed portion of a large table.
#[derive(Clone, Debug, PartialEq)]
pub struct TableChunk {
    /// Deterministic, zero-based table identifier.
    pub table_id: u64,
    /// Origin of the table structure.
    pub source: SourceKind,
    /// Header cells, repeated in every chunk.
    pub header: Vec<Span>,
    /// Data rows of this chunk.
    pub rows: Vec<Vec<Span>>,
    /// Per-column alignment, repeated in every chunk.
    pub align: Vec<Align>,
    /// `true` only for the first chunk of a table.
    pub is_first: bool,
    /// `true` only for the last chunk of a table.
    pub is_last: bool,
    /// Sidecar metadata of the table.
    pub annotations: Annotations,
}

/// A single event of the IR stream.
#[derive(Clone, Debug, PartialEq)]
pub enum IrEvent {
    /// A complete block.
    Block(Block),
    /// A portion of a streamed table.
    TableChunk(TableChunk),
}

/// Boxed, sendable stream of IR events.
pub type IrStream = Box<dyn Iterator<Item = Result<IrEvent, DecodeError>> + Send>;

impl Block {
    /// Creates a block without annotations.
    pub fn new(kind: BlockKind, source: SourceKind) -> Self {
        Self {
            kind,
            source,
            annotations: Annotations::new(),
        }
    }

    /// Creates a block with the given annotations.
    pub fn with_annotations(kind: BlockKind, source: SourceKind, annotations: Annotations) -> Self {
        Self {
            kind,
            source,
            annotations,
        }
    }
}

impl TableChunk {
    /// Checks the internal invariants of a single chunk.
    ///
    /// A chunk is well formed when header, alignment and every row have the
    /// same width. Empty rows are allowed only for the single chunk that
    /// carries a header and no data rows.
    pub fn validate(&self) -> Result<(), DecodeError> {
        let expected = if !self.header.is_empty() {
            self.header.len()
        } else if !self.align.is_empty() {
            self.align.len()
        } else {
            self.rows.first().map_or(0, Vec::len)
        };

        if !self.header.is_empty()
            && !self.align.is_empty()
            && self.header.len() != self.align.len()
        {
            return Err(DecodeError::Protocol(format!(
                "table {} header/align length mismatch: {} vs {}",
                self.table_id,
                self.header.len(),
                self.align.len()
            )));
        }
        if expected > MAX_COLUMNS {
            return Err(DecodeError::Protocol(format!(
                "table {} has {} columns, limit is {}",
                self.table_id, expected, MAX_COLUMNS
            )));
        }
        if let Some((index, row)) = self
            .rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.len() != expected)
        {
            return Err(DecodeError::Protocol(format!(
                "table {} row {} has {} columns, expected {}",
                self.table_id,
                index,
                row.len(),
                expected
            )));
        }
        if self.rows.is_empty() && !(self.is_first && self.is_last && !self.header.is_empty()) {
            return Err(DecodeError::Protocol(format!(
                "table {} has no rows and is not a single header-only chunk",
                self.table_id
            )));
        }
        Ok(())
    }
}

impl IrEvent {
    /// Returns `true` if this event starts or ends a streamed table.
    pub fn is_table_boundary(&self) -> bool {
        matches!(self, Self::TableChunk(chunk) if chunk.is_first || chunk.is_last)
    }
}

#[derive(Debug)]
struct ActiveTable {
    table_id: u64,
    header: Vec<Span>,
    align: Vec<Align>,
}

/// Stateful validator of the `TableChunk` protocol across an IR stream.
///
/// [`TableChunk::validate`] checks a single chunk; this validator checks that
/// `is_first`/`is_last` occur exactly once per table, that `header`/`align` are
/// identical in every chunk, that table ids are assigned as `0, 1, 2, ...` and
/// that no other event interrupts an open table.
#[derive(Debug)]
pub struct TableChunkValidator {
    active: Option<ActiveTable>,
    next_table_id: u64,
}

impl Default for TableChunkValidator {
    fn default() -> Self {
        Self::new()
    }
}

impl TableChunkValidator {
    /// Creates a validator expecting table id `0`.
    pub fn new() -> Self {
        Self {
            active: None,
            next_table_id: 0,
        }
    }

    /// Validates one event of the stream.
    pub fn validate(&mut self, event: &IrEvent) -> Result<(), DecodeError> {
        match event {
            IrEvent::Block(_) => {
                if self.active.is_some() {
                    return Err(DecodeError::Protocol(
                        "table interrupted by a block event".into(),
                    ));
                }
                Ok(())
            }
            IrEvent::TableChunk(chunk) => self.validate_chunk(chunk),
        }
    }

    /// Checks that the stream does not end with an unclosed table.
    pub fn finish(&self) -> Result<(), DecodeError> {
        if let Some(active) = &self.active {
            return Err(DecodeError::Protocol(format!(
                "table {} ended without is_last",
                active.table_id
            )));
        }
        Ok(())
    }

    fn validate_chunk(&mut self, chunk: &TableChunk) -> Result<(), DecodeError> {
        chunk.validate()?;
        match self.active.as_ref() {
            Some(active) => {
                if chunk.is_first {
                    return Err(DecodeError::Protocol(format!(
                        "duplicate is_first for table {}",
                        active.table_id
                    )));
                }
                if chunk.table_id != active.table_id {
                    return Err(DecodeError::Protocol(format!(
                        "table id changed mid-table: {} -> {}",
                        active.table_id, chunk.table_id
                    )));
                }
                if chunk.header != active.header {
                    return Err(DecodeError::Protocol(format!(
                        "header mismatch in table {}",
                        chunk.table_id
                    )));
                }
                if chunk.align != active.align {
                    return Err(DecodeError::Protocol(format!(
                        "align mismatch in table {}",
                        chunk.table_id
                    )));
                }
            }
            None => {
                if !chunk.is_first {
                    return Err(DecodeError::Protocol(
                        "first chunk of a table is missing is_first".into(),
                    ));
                }
                if chunk.table_id != self.next_table_id {
                    return Err(DecodeError::Protocol(format!(
                        "expected table id {}, got {}",
                        self.next_table_id, chunk.table_id
                    )));
                }
                self.active = Some(ActiveTable {
                    table_id: chunk.table_id,
                    header: chunk.header.clone(),
                    align: chunk.align.clone(),
                });
            }
        }
        if chunk.is_last {
            self.active = None;
            self.next_table_id = self.next_table_id.saturating_add(1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(values: &[&str]) -> Vec<Span> {
        values
            .iter()
            .map(|value| Span::Text((*value).into()))
            .collect()
    }

    fn rows(values: &[&[&str]]) -> Vec<Vec<Span>> {
        values.iter().map(|row| spans(row)).collect()
    }

    fn chunk(
        table_id: u64,
        first: bool,
        last: bool,
        header: &[&str],
        table_rows: &[&[&str]],
        align_len: usize,
    ) -> TableChunk {
        TableChunk {
            table_id,
            source: SourceKind::Native,
            header: spans(header),
            rows: rows(table_rows),
            align: vec![Align::None; align_len],
            is_first: first,
            is_last: last,
            annotations: Annotations::new(),
        }
    }

    fn assert_protocol_error(result: Result<(), DecodeError>) {
        assert!(matches!(result, Err(DecodeError::Protocol(_))));
    }

    #[test]
    fn golden_variants_are_cloneable_debuggable_and_equal() {
        let spans = vec![
            Span::Text("t".into()),
            Span::Bold(vec![Span::Text("b".into())]),
            Span::Italic(vec![Span::Text("i".into())]),
            Span::Code("c".into()),
            Span::Link {
                href: "u".into(),
                spans: vec![Span::Text("l".into())],
            },
        ];
        let aligns = [Align::None, Align::Left, Align::Center, Align::Right];
        let sources = [SourceKind::Native, SourceKind::Detected, SourceKind::Raw];
        let values = [
            AnnotationValue::Bool(true),
            AnnotationValue::Int(1),
            AnnotationValue::Float(0.5),
            AnnotationValue::Str("s".into()),
            AnnotationValue::List(vec![AnnotationValue::Bool(false)]),
        ];
        let kinds = vec![
            BlockKind::Heading {
                level: 1,
                spans: spans.clone(),
            },
            BlockKind::Paragraph {
                spans: spans.clone(),
            },
            BlockKind::Table {
                header: spans.clone(),
                rows: rows(&[&["1", "2"]]),
                align: aligns.to_vec(),
            },
            BlockKind::List {
                ordered: true,
                start: 3,
                items: vec![ListItem {
                    depth: 0,
                    task: Some(true),
                    blocks: vec![],
                }],
            },
            BlockKind::CodeBlock {
                lang: Some("rust".into()),
                text: "fn main() {}".into(),
            },
            BlockKind::Quote { blocks: vec![] },
            BlockKind::Rule,
            BlockKind::Image {
                src: "a.png".into(),
                alt: "a".into(),
            },
            BlockKind::Unknown {
                raw: "???".into(),
                hint: Some("h".into()),
            },
        ];

        for kind in kinds {
            let block = Block::new(kind, SourceKind::Raw);
            assert_eq!(block.clone(), block);
            assert!(!format!("{block:?}").is_empty());
        }
        for span in spans {
            assert_eq!(span.clone(), span);
        }
        for align in aligns {
            assert_eq!(align.clone(), align);
        }
        for source in sources {
            assert_eq!(source.clone(), source);
        }
        for value in values {
            assert_eq!(value.clone(), value);
        }

        let mut annotations = Annotations::new();
        annotations.insert(ANNOTATION_RULE.into(), AnnotationValue::Str("r".into()));
        let block = Block::with_annotations(BlockKind::Rule, SourceKind::Detected, annotations);
        assert!(block.annotations.contains_key(ANNOTATION_RULE));

        let event = IrEvent::Block(block);
        assert_eq!(event.clone(), event);
        assert!(!event.is_table_boundary());
    }

    #[test]
    fn annotations_follow_sorted_key_order() {
        let mut annotations = Annotations::new();
        annotations.insert(ANNOTATION_RULE.into(), AnnotationValue::Str("r".into()));
        annotations.insert(ANNOTATION_CONFIDENCE.into(), AnnotationValue::Float(0.5));
        annotations.insert(ANNOTATION_HAS_HEADER.into(), AnnotationValue::Bool(true));
        let keys: Vec<&str> = annotations.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["confidence", "has_header", "rule"]);
    }

    #[test]
    fn validate_accepts_regular_and_header_only_chunks() {
        assert!(
            chunk(0, true, true, &["a", "b"], &[&["1", "2"], &["3", "4"]], 2)
                .validate()
                .is_ok()
        );
        assert!(chunk(0, true, true, &["a", "b"], &[], 2).validate().is_ok());
        assert!(chunk(0, true, true, &[], &[&["1", "2"], &["3", "4"]], 0)
            .validate()
            .is_ok());
    }

    #[test]
    fn validate_rejects_inconsistent_widths_and_empty_multi_chunks() {
        assert_protocol_error(chunk(0, true, true, &["a", "b"], &[&["1", "2"]], 1).validate());
        assert_protocol_error(chunk(0, true, true, &["a", "b"], &[&["1"]], 2).validate());
        assert_protocol_error(chunk(0, true, false, &["a", "b"], &[], 2).validate());

        let wide = vec!["x"; MAX_COLUMNS + 1];
        assert_protocol_error(chunk(0, true, true, &wide, &[], wide.len()).validate());
    }

    #[test]
    fn validator_accepts_three_chunk_table_and_a_following_table() {
        let mut validator = TableChunkValidator::new();
        assert!(validator
            .validate(&IrEvent::Block(Block::new(
                BlockKind::Rule,
                SourceKind::Native
            )))
            .is_ok());
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                true,
                false,
                &["a", "b"],
                &[&["1", "2"]],
                2
            )))
            .is_ok());
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                false,
                false,
                &["a", "b"],
                &[&["3", "4"]],
                2
            )))
            .is_ok());
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                false,
                true,
                &["a", "b"],
                &[&["5", "6"]],
                2
            )))
            .is_ok());
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                1,
                true,
                true,
                &["x"],
                &[&["y"]],
                1
            )))
            .is_ok());
        assert!(validator.finish().is_ok());
    }

    #[test]
    fn validator_rejects_missing_and_duplicated_first() {
        let mut validator = TableChunkValidator::new();
        assert_protocol_error(validator.validate(&IrEvent::TableChunk(chunk(
            0,
            false,
            true,
            &["a"],
            &[&["1"]],
            1,
        ))));

        let mut validator = TableChunkValidator::new();
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                true,
                false,
                &["a"],
                &[&["1"]],
                1
            )))
            .is_ok());
        assert_protocol_error(validator.validate(&IrEvent::TableChunk(chunk(
            0,
            true,
            true,
            &["a"],
            &[&["2"]],
            1,
        ))));
    }

    #[test]
    fn validator_rejects_header_align_and_id_mismatches() {
        let mut validator = TableChunkValidator::new();
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                true,
                false,
                &["a"],
                &[&["1"]],
                1
            )))
            .is_ok());
        assert_protocol_error(validator.validate(&IrEvent::TableChunk(chunk(
            0,
            false,
            true,
            &["b"],
            &[&["2"]],
            1,
        ))));

        let mut validator = TableChunkValidator::new();
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                true,
                false,
                &[],
                &[&["1"]],
                1
            )))
            .is_ok());
        assert_protocol_error(validator.validate(&IrEvent::TableChunk(chunk(
            0,
            false,
            true,
            &[],
            &[&["1", "2"]],
            2,
        ))));

        let mut validator = TableChunkValidator::new();
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                true,
                true,
                &["a"],
                &[&["1"]],
                1
            )))
            .is_ok());
        assert_protocol_error(validator.validate(&IrEvent::TableChunk(chunk(
            0,
            true,
            true,
            &["a"],
            &[&["2"]],
            1,
        ))));
    }

    #[test]
    fn validator_rejects_events_after_last_and_unclosed_tables() {
        let mut validator = TableChunkValidator::new();
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                true,
                true,
                &["a"],
                &[&["1"]],
                1
            )))
            .is_ok());
        assert_protocol_error(validator.validate(&IrEvent::TableChunk(chunk(
            0,
            false,
            true,
            &["a"],
            &[&["2"]],
            1,
        ))));

        let mut validator = TableChunkValidator::new();
        assert!(validator
            .validate(&IrEvent::TableChunk(chunk(
                0,
                true,
                false,
                &["a"],
                &[&["1"]],
                1
            )))
            .is_ok());
        assert_protocol_error(validator.validate(&IrEvent::Block(Block::new(
            BlockKind::Rule,
            SourceKind::Native,
        ))));
        assert_protocol_error(validator.finish());
    }

    #[test]
    fn table_boundary_detects_first_and_last_chunks() {
        assert!(
            IrEvent::TableChunk(chunk(0, true, false, &["a"], &[&["1"]], 1)).is_table_boundary()
        );
        assert!(
            IrEvent::TableChunk(chunk(0, false, true, &["a"], &[&["2"]], 1)).is_table_boundary()
        );
        assert!(
            !IrEvent::TableChunk(chunk(0, false, false, &["a"], &[&["3"]], 1)).is_table_boundary()
        );
    }

    #[test]
    fn public_stream_types_satisfy_contract_bounds() {
        fn assert_clone_debug_partial_eq<T: Clone + std::fmt::Debug + PartialEq>() {}
        fn assert_send<T: Send>() {}

        assert_clone_debug_partial_eq::<Block>();
        assert_clone_debug_partial_eq::<Span>();
        assert_clone_debug_partial_eq::<ListItem>();
        assert_clone_debug_partial_eq::<BlockKind>();
        assert_clone_debug_partial_eq::<TableChunk>();
        assert_clone_debug_partial_eq::<IrEvent>();
        assert_send::<IrEvent>();
        assert_send::<IrStream>();
    }

    #[test]
    fn validate_accepts_every_first_last_combination_with_rows() {
        for (first, last) in [(true, true), (true, false), (false, true), (false, false)] {
            assert!(chunk(0, first, last, &["a", "b"], &[&["1", "2"]], 2)
                .validate()
                .is_ok());
        }
    }

    #[test]
    fn validator_assigns_table_ids_deterministically_and_resets_after_last() {
        let mut validator = TableChunkValidator::new();
        for table_id in 0..3 {
            assert!(validator
                .validate(&IrEvent::TableChunk(chunk(
                    table_id,
                    true,
                    true,
                    &["a"],
                    &[&["1"]],
                    1
                )))
                .is_ok());
            assert!(validator
                .validate(&IrEvent::Block(Block::new(
                    BlockKind::Rule,
                    SourceKind::Native
                )))
                .is_ok());
        }
        assert!(validator.finish().is_ok());
    }

    #[test]
    fn validator_rejects_a_nonzero_first_table_id() {
        let mut validator = TableChunkValidator::new();
        assert_protocol_error(validator.validate(&IrEvent::TableChunk(chunk(
            1,
            true,
            true,
            &["a"],
            &[&["1"]],
            1,
        ))));
    }

    #[test]
    fn validator_finish_is_ok_for_an_empty_or_default_stream() {
        assert!(TableChunkValidator::new().finish().is_ok());
        assert!(TableChunkValidator::default().finish().is_ok());
    }
}
