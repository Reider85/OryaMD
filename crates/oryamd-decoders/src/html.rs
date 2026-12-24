//! Streaming HTML decoder for the MVP (E2-3).
//!
//! The document is tokenized incrementally with `html5ever::tokenizer`; no
//! full DOM is built. Tokens are folded into IR blocks and bounded
//! [`TableChunk`] events as soon as their element closes, strictly on demand
//! of the caller pulling the `IrStream` (no read-ahead). In single-threaded
//! pipelines the tokenizer runs in the calling thread without spawning a
//! background worker; see [`HtmlDecoder::single_threaded`].

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read};

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use oryamd_core::{
    Align, AnnotationValue, Annotations, Block, BlockKind, ByteSource, ConfigError, DecodeCfg,
    DecodeError, FileFormat, FormatError, IoError, IrEvent, IrStream, ListItem, SourceKind, Span,
    TableChunk, ANNOTATION_MERGED_CELLS, ANNOTATION_ORIGINAL_MARKER, MAX_COLUMNS,
    PARAGRAPH_MAX_BYTES,
};

use crate::detect::{classify_head, format_id};
use crate::encoding::{decode_to_utf8_with_warnings, resolve_encoding, ENCODING_SAMPLE_MAX_BYTES};

const MAX_STACK_DEPTH: usize = 256;
const MAX_MERGED_CELLS: usize = 1024;
const HTML_READ_CHUNK_BYTES: usize = 32 * 1024;

/// Streaming decoder for HTML input.
///
/// Recognizes native headings, paragraphs, inline markup, lists, code blocks,
/// images and tables; tables are emitted as bounded chunks with a single
/// monotonically increasing `table_id`. An optional simple CSS selector
/// restricts the output to matching subtrees.
///
/// The tokenizer is driven lazily (no read-ahead race). [`HtmlDecoder::new`]
/// uses a background tokenizer thread so the `!Send` `html5ever` tokenizer can
/// back an `IrStream`; [`HtmlDecoder::single_threaded`] keeps the tokenizer in
/// the calling thread's TLS slot and spawns no thread at all (BF-06).
///
/// A `<pre>` element produces a `CodeBlock` whose text contains all descendant
/// text verbatim (nested `code`, `b`, `span` and unknown tags do not split it).
/// The language is taken from `class="language-..."` on `<pre>` or a nested
/// `<code>`; the nested `<code>` takes precedence over `<pre>`. `<code>` outside
/// `<pre>` produces a `Span::Code` that preserves internal whitespace.
///
/// Element nesting is bounded by `MAX_STACK_DEPTH` (256 open frames): deeper
/// tags are never pushed onto the stack, so the stack cannot grow without
/// limit. Their text is routed by `push_text` to the nearest span/code
/// receiver that is still on the stack, which keeps every character (§2.5);
/// the end tag of a dropped frame is accounted for by an internal counter so
/// that it cannot close a real frame early. Raw elements (`script`, `style`,
/// `title`, `textarea`) keep their raw tokenizer state even when dropped, and
/// their characters are suppressed exactly like a skipped frame would. The
/// depth overflow is reported as one aggregated WARN per decode.
///
/// Void elements (`img`, `hr`, `br`, `input`, `meta`, ...) never push a frame.
/// When a CSS selector matches one, the element itself is emitted and the
/// selection ends immediately afterwards: a void element has no subtree whose
/// end tag could clear `selection_root`, so without this rule the selection
/// would stay active and swallow the rest of the document. A void element met
/// *inside* an already active selection does not close that selection.
///
/// Tables follow the GFM-compatible header policy: the first `<tr>` is always
/// the header, regardless of `<thead>` or `<th>`. The canonical column width is
/// the effective `colspan` sum of that first row; `align` is repeated with the
/// same width in every chunk. Extra cells in later rows are folded into the
/// last column separated by a space (with a WARN), never dropping characters.
/// Each cell occupies exactly one column of [`TableChunk`]: a cell with one
/// inline span keeps that span (including `Bold`/`Italic`/`Code`/`Link`), while
/// a cell with several inline spans is flattened into `Span::Text` with its
/// text preserved. `colspan`/`rowspan` are expanded into empty placeholder
/// cells (a `rowspan` value is not duplicated in following rows) and recorded
/// in `annotations["merged_cells"]` as `{row, col, rowspan, colspan}` with an
/// effective zero-based `col` (row `0` is the header). Both `table_chunk_rows`
/// and `table_chunk_bytes` bound only the current chunk, with a single-row
/// lookahead for a correct `is_last`.
pub struct HtmlDecoder {
    background_tokenizer: bool,
}

impl HtmlDecoder {
    /// Creates an HTML decoder with a background tokenizer worker thread.
    pub fn new() -> Self {
        Self {
            background_tokenizer: true,
        }
    }

    /// Creates an HTML decoder for single-threaded pipelines: the tokenizer
    /// is pulled lazily in the calling thread with no `std::thread::spawn`.
    ///
    /// The returned [`IrStream`] must be consumed on the thread that called
    /// `decode`; only one such stream may be active per thread at a time.
    pub fn single_threaded() -> Self {
        Self {
            background_tokenizer: false,
        }
    }
}

impl Default for HtmlDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::Decoder for HtmlDecoder {
    fn id(&self) -> &'static str {
        format_id(FileFormat::Html)
    }

    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool {
        classify_head(head, ext).is_ok_and(|format| format == FileFormat::Html)
    }

    fn decode(&self, src: ByteSource, cfg: &DecodeCfg) -> Result<IrStream, DecodeError> {
        let parts = HtmlIterParts::from_source(src, cfg)?;
        if self.background_tokenizer {
            Ok(Box::new(HtmlStream::new(parts)?))
        } else {
            Ok(Box::new(HtmlLocalStream::new(parts.into_iter())))
        }
    }
}

/// `Send` inputs needed to construct the `!Send` [`HtmlIter`]. The tokenizer
/// itself is created on the thread that will poll events, so `decode` can be
/// called from any thread while still returning an `IrStream: Send`.
struct HtmlIterParts {
    reader: Box<dyn Read + Send>,
    selector: Option<Selector>,
    row_limit: usize,
    byte_limit: usize,
}

impl HtmlIterParts {
    fn from_source(mut src: ByteSource, cfg: &DecodeCfg) -> Result<Self, DecodeError> {
        let selector = Selector::parse(cfg.html_selector.as_deref())?;
        let sample = src.read_head(ENCODING_SAMPLE_MAX_BYTES)?;
        let encoding = resolve_encoding(&cfg.encoding, &sample)?;
        let reader = decode_to_utf8_with_warnings(src, encoding);
        Ok(Self {
            reader: Box::new(reader),
            selector,
            row_limit: cfg.table_chunk_rows,
            byte_limit: cfg.table_chunk_bytes,
        })
    }

    fn into_iter(self) -> HtmlIter {
        let state = ParserState::new(self.selector, self.row_limit, self.byte_limit);
        let sink = HtmlSink {
            state: std::cell::RefCell::new(state),
        };
        let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
        HtmlIter {
            reader: self.reader,
            tokenizer,
            queue: BufferQueue::default(),
            buf: vec![0u8; HTML_READ_CHUNK_BYTES],
            carry: Vec::new(),
            eof: false,
            finished: false,
            fatal: None,
        }
    }
}

fn config_error(message: impl Into<String>) -> DecodeError {
    DecodeError::Config(ConfigError::Other(message.into()))
}

/// A small subset of CSS selectors: `tag`, `.class`, `#id`, `tag.class`,
/// `tag#id`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Selector {
    tag: Option<String>,
    class: Option<String>,
    id: Option<String>,
}

impl Selector {
    fn parse(input: Option<&str>) -> Result<Option<Self>, DecodeError> {
        let Some(raw) = input else {
            return Ok(None);
        };
        let mut rest = raw.trim();
        if rest.is_empty() {
            return Err(config_error("HTML selector is empty"));
        }

        let mut tag = None;
        let mut class = None;
        let mut id = None;
        if !rest.starts_with('.') && !rest.starts_with('#') {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .unwrap_or(rest.len());
            if end == 0 || !rest.as_bytes()[0].is_ascii_alphabetic() {
                return Err(config_error(format!("unsupported HTML selector: {raw}")));
            }
            tag = Some(rest[..end].to_ascii_lowercase());
            rest = &rest[end..];
        }

        while !rest.is_empty() {
            let (slot, prefix) = match rest.as_bytes()[0] {
                b'.' => (&mut class, '.'),
                b'#' => (&mut id, '#'),
                _ => return Err(config_error(format!("unsupported HTML selector: {raw}"))),
            };
            if slot.is_some() {
                return Err(config_error(format!("unsupported HTML selector: {raw}")));
            }
            rest = &rest[prefix.len_utf8()..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(rest.len());
            if end == 0 {
                return Err(config_error(format!("unsupported HTML selector: {raw}")));
            }
            *slot = Some(rest[..end].to_owned());
            rest = &rest[end..];
        }

        Ok(Some(Self { tag, class, id }))
    }

    fn matches(&self, name: &str, attrs: &[(String, String)]) -> bool {
        if self.tag.as_deref().is_some_and(|tag| tag != name) {
            return false;
        }
        if let Some(class) = &self.class {
            let found = attr(attrs, "class")
                .is_some_and(|value| value.split_ascii_whitespace().any(|part| part == class));
            if !found {
                return false;
            }
        }
        if let Some(id) = &self.id {
            if attr(attrs, "id") != Some(id.as_str()) {
                return false;
            }
        }
        true
    }
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[derive(Clone, Copy, Debug)]
enum InlineKind {
    Bold,
    Italic,
    Code,
    Link,
}

struct RowCell {
    spans: Vec<Span>,
    align: Align,
    colspan: usize,
    rowspan: usize,
}

enum FrameKind {
    Block {
        spans: Vec<Span>,
        native: bool,
        level: Option<u8>,
        deferred: Vec<Block>,
    },
    Code {
        lang: Option<String>,
        text: String,
    },
    Inline {
        kind: InlineKind,
        spans: Vec<Span>,
        href: String,
    },
    Quote {
        blocks: Vec<Block>,
        pending: Vec<Span>,
    },
    List {
        ordered: bool,
        start: u32,
        items: Vec<ListItem>,
        markers: Vec<String>,
    },
    ListItem {
        depth: u8,
        task: Option<bool>,
        blocks: Vec<Block>,
        pending: Vec<Span>,
        marker: Option<String>,
        deferred: Vec<Block>,
    },
    Cell {
        spans: Vec<Span>,
        align: Align,
        colspan: usize,
        rowspan: usize,
    },
    Row {
        cells: Vec<RowCell>,
    },
    Table,
    Skip,
    Opaque,
}

impl FrameKind {
    fn has_spans(&self) -> bool {
        matches!(
            self,
            Self::Block { .. }
                | Self::Inline { .. }
                | Self::Quote { .. }
                | Self::ListItem { .. }
                | Self::Cell { .. }
        )
    }

    fn spans_mut(&mut self) -> Option<&mut Vec<Span>> {
        match self {
            Self::Block { spans, .. }
            | Self::Inline { spans, .. }
            | Self::Quote { pending: spans, .. }
            | Self::ListItem { pending: spans, .. }
            | Self::Cell { spans, .. } => Some(spans),
            _ => None,
        }
    }
}

struct Frame {
    name: String,
    kind: FrameKind,
}

struct TableState {
    id: u64,
    header: Vec<Span>,
    align: Vec<Align>,
    rows: Vec<Vec<Span>>,
    pending: Option<Vec<Span>>,
    merged: Vec<AnnotationValue>,
    rowspans: BTreeMap<usize, usize>,
    next_row: i64,
    bytes: usize,
    emitted_any: bool,
    row_limit: usize,
    byte_limit: usize,
}

impl TableState {
    fn new(id: u64, row_limit: usize, byte_limit: usize) -> Self {
        Self {
            id,
            header: Vec::new(),
            align: Vec::new(),
            rows: Vec::new(),
            pending: None,
            merged: Vec::new(),
            rowspans: BTreeMap::new(),
            next_row: 0,
            bytes: 0,
            emitted_any: false,
            row_limit: row_limit.max(1),
            byte_limit: byte_limit.max(1),
        }
    }

    fn record_merged(&mut self, row: i64, col: usize, rowspan: usize, colspan: usize) -> bool {
        if self.merged.len() >= MAX_MERGED_CELLS {
            return false;
        }
        self.merged.push(AnnotationValue::List(vec![
            AnnotationValue::Int(row),
            AnnotationValue::Int(col as i64),
            AnnotationValue::Int(rowspan as i64),
            AnnotationValue::Int(colspan as i64),
        ]));
        true
    }

    fn add_row(&mut self, row: Vec<Span>) -> bool {
        if let Some(pending) = self.pending.take() {
            self.bytes += row_bytes(&pending);
            self.rows.push(pending);
        }
        let candidate = self.bytes + row_bytes(&row);
        if !self.rows.is_empty()
            && (self.rows.len() >= self.row_limit || candidate >= self.byte_limit)
        {
            self.pending = Some(row);
            return true;
        }
        self.bytes = candidate;
        self.rows.push(row);
        false
    }
}

#[derive(Default)]
struct Warnings {
    depth_overflow: usize,
    parse_errors: usize,
    unmatched_end: usize,
    merged_overflow: usize,
    table_overflow: usize,
}

impl Warnings {
    fn emit(&mut self) {
        if self.depth_overflow > 0 {
            tracing::warn!(
                target: "oryamd_decoders::html",
                count = self.depth_overflow,
                "HTML nesting limit reached; deeper tags were ignored"
            );
            self.depth_overflow = 0;
        }
        if self.parse_errors > 0 {
            tracing::warn!(
                target: "oryamd_decoders::html",
                count = self.parse_errors,
                "HTML tokenizer reported parse errors"
            );
            self.parse_errors = 0;
        }
        if self.unmatched_end > 0 {
            tracing::warn!(
                target: "oryamd_decoders::html",
                count = self.unmatched_end,
                "unmatched HTML end tags were ignored"
            );
            self.unmatched_end = 0;
        }
        if self.merged_overflow > 0 {
            tracing::warn!(
                target: "oryamd_decoders::html",
                count = self.merged_overflow,
                "too many merged cells; extra entries were dropped"
            );
            self.merged_overflow = 0;
        }
        if self.table_overflow > 0 {
            tracing::warn!(
                target: "oryamd_decoders::html",
                count = self.table_overflow,
                "HTML table rows exceeded header width; extra cells were folded into the last column"
            );
            self.table_overflow = 0;
        }
    }
}

struct ParserState {
    events: VecDeque<Result<IrEvent, DecodeError>>,
    stack: Vec<Frame>,
    /// Open elements dropped by `MAX_STACK_DEPTH` whose end tags are still
    /// expected. Names above the limit are not tracked to keep memory bounded.
    suppressed: usize,
    /// Raw element dropped by `MAX_STACK_DEPTH`; its characters are suppressed
    /// until the matching end tag arrives.
    raw_suppressed: Option<String>,
    loose: Vec<Span>,
    table: Option<TableState>,
    selector: Option<Selector>,
    selection_root: Option<usize>,
    matched_any: bool,
    next_table_id: u64,
    table_limits: (usize, usize),
    warnings: Warnings,
    fatal: Option<DecodeError>,
}

impl ParserState {
    fn new(selector: Option<Selector>, row_limit: usize, byte_limit: usize) -> Self {
        Self {
            events: VecDeque::new(),
            stack: Vec::new(),
            suppressed: 0,
            raw_suppressed: None,
            loose: Vec::new(),
            table: None,
            selector,
            selection_root: None,
            matched_any: false,
            next_table_id: 0,
            table_limits: (row_limit, byte_limit),
            warnings: Warnings::default(),
            fatal: None,
        }
    }

    fn process(&mut self, token: Token) -> TokenSinkResult<()> {
        if self.fatal.is_some() {
            return TokenSinkResult::Continue;
        }
        match token {
            Token::CharacterTokens(text) => {
                self.push_text(&text, false);
            }
            Token::TagToken(tag) => {
                let name = &*tag.name;
                let attrs = tag
                    .attrs
                    .iter()
                    .map(|attribute| {
                        (
                            (*attribute.name.local).to_owned(),
                            attribute.value.to_string(),
                        )
                    })
                    .collect::<Vec<_>>();
                if tag.kind == html5ever::tokenizer::StartTag {
                    return self.start(&name.to_ascii_lowercase(), &attrs, tag.self_closing);
                }
                self.end(&name.to_ascii_lowercase());
            }
            Token::ParseError(_) => self.warnings.parse_errors += 1,
            Token::DoctypeToken(_)
            | Token::CommentToken(_)
            | Token::NullCharacterToken
            | Token::EOFToken => {}
        }
        TokenSinkResult::Continue
    }

    /// Starts a selection on `name` when a selector is configured and no
    /// selection is active yet. Returns `true` when this element itself
    /// started the selection.
    fn match_selector(&mut self, name: &str, attrs: &[(String, String)]) -> bool {
        if self.selection_root.is_some() {
            return false;
        }
        let matched = self
            .selector
            .as_ref()
            .is_some_and(|selector| selector.matches(name, attrs));
        if !matched {
            return false;
        }
        self.selection_root = Some(self.stack.len());
        self.matched_any = true;
        true
    }

    /// Handles a void element. It never pushes a frame, so a selection that
    /// starts on it has no subtree whose end tag could clear `selection_root`:
    /// the element is emitted (when selected) and the selection ends right
    /// after, so the rest of the document is not swallowed. A void element
    /// inside an already active selection leaves that selection open.
    fn start_void(&mut self, name: &str, attrs: &[(String, String)]) -> TokenSinkResult<()> {
        let matched_here = self.match_selector(name, attrs);
        if self.in_pre_code() {
            // Descendants of `<pre>` are text only: `<br>` becomes a line
            // break, other void elements are ignored so the code stays intact.
            if name == "br" {
                self.push_text("\n", true);
            }
            if matched_here {
                self.selection_root = None;
            }
            return TokenSinkResult::Continue;
        }
        if is_block_tag(name) {
            self.flush_loose();
        }
        match name {
            "br" => self.push_text("\n", true),
            "hr" => self.emit_block(Block::new(BlockKind::Rule, SourceKind::Native)),
            "img" => {
                let src = attr(attrs, "src").unwrap_or("").to_owned();
                let alt = attr(attrs, "alt").unwrap_or("").to_owned();
                self.emit_block(Block::new(
                    BlockKind::Image { src, alt },
                    SourceKind::Native,
                ));
            }
            _ => {}
        }
        if matched_here {
            self.selection_root = None;
        }
        TokenSinkResult::Continue
    }

    fn start(
        &mut self,
        name: &str,
        attrs: &[(String, String)],
        self_closing: bool,
    ) -> TokenSinkResult<()> {
        if is_void(name) {
            return self.start_void(name, attrs);
        }
        if self.stack.len() >= MAX_STACK_DEPTH {
            // `MAX_STACK_DEPTH` is a hard memory bound: deeper elements never
            // push a frame. Their text still reaches the nearest span/code
            // receiver chosen by `push_text`, so no character is lost, and
            // `suppressed` accounts for the end tag owed to this frame so it
            // cannot close a real frame early.
            self.warnings.depth_overflow += 1;
            if let Some(kind) = raw_kind(name) {
                // Raw content is not parsed as markup; `push_text` drops its
                // characters until `end` sees the matching end tag, exactly
                // like a `FrameKind::Skip` frame would.
                self.raw_suppressed = Some(name.to_owned());
                return TokenSinkResult::RawData(kind);
            }
            if !self_closing {
                self.suppressed += 1;
            }
            return TokenSinkResult::Continue;
        }

        self.match_selector(name, attrs);
        let active = self.selector.is_none() || self.selection_root.is_some();
        if !active {
            self.stack.push(Frame {
                name: name.to_owned(),
                kind: FrameKind::Opaque,
            });
            return TokenSinkResult::Continue;
        }

        if self.in_pre_code() {
            // Descendants of `<pre>` are opaque text containers: no span/block
            // frame is pushed above `FrameKind::Code`, so `push_text` always
            // routes their text into the code block without collapsing it.
            if name == "code" {
                if let Some(lang) = language_from_class(attrs) {
                    if let Some(frame) = self
                        .stack
                        .iter_mut()
                        .rev()
                        .find(|frame| matches!(frame.kind, FrameKind::Code { .. }))
                    {
                        if let FrameKind::Code { lang: slot, .. } = &mut frame.kind {
                            *slot = Some(lang);
                        }
                    }
                }
            }
            match name {
                "br" => self.push_text("\n", true),
                "hr" | "img" => {}
                _ => self.push(name, FrameKind::Opaque),
            }
            if self_closing && !matches!(name, "br" | "hr" | "img") {
                self.end(name);
            }
            return match name {
                "script" => TokenSinkResult::RawData(RawKind::ScriptData),
                "style" => TokenSinkResult::RawData(RawKind::Rawtext),
                "title" | "textarea" => TokenSinkResult::RawData(RawKind::Rcdata),
                _ => TokenSinkResult::Continue,
            };
        }

        if is_block_tag(name) {
            self.flush_loose();
        }

        let mut raw_state = None;
        let mut pushed = false;
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name.as_bytes()[1] - b'0';
                self.push(
                    name,
                    FrameKind::Block {
                        spans: Vec::new(),
                        native: true,
                        level: Some(level),
                        deferred: Vec::new(),
                    },
                );
                pushed = true;
            }
            "p" => {
                self.push(
                    name,
                    FrameKind::Block {
                        spans: Vec::new(),
                        native: true,
                        level: None,
                        deferred: Vec::new(),
                    },
                );
                pushed = true;
            }
            "div" => {
                self.push(
                    name,
                    FrameKind::Block {
                        spans: Vec::new(),
                        native: false,
                        level: None,
                        deferred: Vec::new(),
                    },
                );
                pushed = true;
            }
            "pre" => {
                self.push(
                    name,
                    FrameKind::Code {
                        lang: language_from_class(attrs),
                        text: String::new(),
                    },
                );
                pushed = true;
            }
            "code" => {
                self.push(
                    name,
                    FrameKind::Inline {
                        kind: InlineKind::Code,
                        spans: Vec::new(),
                        href: String::new(),
                    },
                );
                pushed = true;
            }
            "strong" | "b" => {
                self.push(
                    name,
                    FrameKind::Inline {
                        kind: InlineKind::Bold,
                        spans: Vec::new(),
                        href: String::new(),
                    },
                );
                pushed = true;
            }
            "em" | "i" => {
                self.push(
                    name,
                    FrameKind::Inline {
                        kind: InlineKind::Italic,
                        spans: Vec::new(),
                        href: String::new(),
                    },
                );
                pushed = true;
            }
            "a" => {
                self.push(
                    name,
                    FrameKind::Inline {
                        kind: InlineKind::Link,
                        spans: Vec::new(),
                        href: attr(attrs, "href").unwrap_or("").to_owned(),
                    },
                );
                pushed = true;
            }
            "br" => self.push_text("\n", true),
            "hr" => self.emit_block(Block::new(BlockKind::Rule, SourceKind::Native)),
            "img" => {
                let src = attr(attrs, "src").unwrap_or("").to_owned();
                let alt = attr(attrs, "alt").unwrap_or("").to_owned();
                self.emit_block(Block::new(
                    BlockKind::Image { src, alt },
                    SourceKind::Native,
                ));
            }
            "ul" | "ol" => {
                let start = if name == "ol" {
                    attr(attrs, "start")
                        .and_then(|value| value.parse::<u32>().ok())
                        .unwrap_or(1)
                } else {
                    1
                };
                self.push(
                    name,
                    FrameKind::List {
                        ordered: name == "ol",
                        start,
                        items: Vec::new(),
                        markers: Vec::new(),
                    },
                );
                pushed = true;
            }
            "li" => {
                self.push(
                    name,
                    FrameKind::ListItem {
                        depth: self.list_depth().saturating_sub(1) as u8,
                        task: None,
                        blocks: Vec::new(),
                        pending: Vec::new(),
                        marker: None,
                        deferred: Vec::new(),
                    },
                );
                pushed = true;
            }
            "blockquote" => {
                self.push(
                    name,
                    FrameKind::Quote {
                        blocks: Vec::new(),
                        pending: Vec::new(),
                    },
                );
                pushed = true;
            }
            "table" => {
                if self.table.is_none() {
                    let id = self.next_table_id;
                    self.next_table_id += 1;
                    let (row_limit, byte_limit) = self.table_limits;
                    self.table = Some(TableState::new(id, row_limit, byte_limit));
                }
                self.push(name, FrameKind::Table);
                pushed = true;
            }
            "thead" => {
                self.push(name, FrameKind::Opaque);
                pushed = true;
            }
            "tr" => {
                self.push(name, FrameKind::Row { cells: Vec::new() });
                pushed = true;
            }
            "th" | "td" => {
                let colspan = attr(attrs, "colspan")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, MAX_COLUMNS);
                let rowspan = attr(attrs, "rowspan")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, MAX_COLUMNS);
                self.push(
                    name,
                    FrameKind::Cell {
                        spans: Vec::new(),
                        align: parse_align(attrs),
                        colspan,
                        rowspan,
                    },
                );
                pushed = true;
            }
            "script" | "style" | "title" | "textarea" => {
                self.push(name, FrameKind::Skip);
                raw_state = raw_kind(name);
                pushed = true;
            }
            "head" => {
                self.push(name, FrameKind::Skip);
                pushed = true;
            }
            _ => {
                self.push(name, FrameKind::Opaque);
                pushed = true;
            }
        }
        if self_closing && pushed {
            self.end(name);
        }
        match raw_state {
            Some(kind) => TokenSinkResult::RawData(kind),
            None => TokenSinkResult::Continue,
        }
    }

    fn end(&mut self, name: &str) {
        if self.raw_suppressed.as_deref() == Some(name) {
            // While the tokenizer is in a raw state it only ever emits the
            // matching end tag, so this closes the dropped raw element.
            self.raw_suppressed = None;
            return;
        }
        if self.suppressed > 0 {
            // This end tag closes an element dropped by `MAX_STACK_DEPTH`.
            // Its name is not tracked (that would defeat the memory bound), so
            // malformed input may close a real frame one tag early; text is
            // never lost either way.
            self.suppressed -= 1;
            return;
        }
        let Some(position) = self.stack.iter().rposition(|frame| frame.name == name) else {
            self.warnings.unmatched_end += 1;
            return;
        };
        while self.stack.len() > position {
            self.close_top();
        }
        if self
            .selection_root
            .is_some_and(|root| self.stack.len() <= root)
        {
            self.selection_root = None;
        }
    }

    fn close_top(&mut self) {
        let Some(Frame { kind, .. }) = self.stack.pop() else {
            return;
        };
        match kind {
            FrameKind::Block {
                spans,
                native,
                level,
                deferred,
            } => {
                let spans = trim_spans(spans);
                if let Some(level) = level {
                    self.emit_block(Block::new(
                        BlockKind::Heading { level, spans },
                        SourceKind::Native,
                    ));
                } else if !spans.is_empty() {
                    let source = if native {
                        SourceKind::Native
                    } else {
                        SourceKind::Raw
                    };
                    self.emit_block(Block::new(BlockKind::Paragraph { spans }, source));
                }
                for block in deferred {
                    self.emit_block(block);
                }
            }
            FrameKind::Code { lang, text } => {
                if !text.is_empty() {
                    self.emit_block(Block::new(
                        BlockKind::CodeBlock { lang, text },
                        SourceKind::Native,
                    ));
                }
            }
            FrameKind::Inline { kind, spans, href } => {
                let span = match kind {
                    InlineKind::Bold => Span::Bold(spans),
                    InlineKind::Italic => Span::Italic(spans),
                    InlineKind::Code => Span::Code(span_text(&spans)),
                    InlineKind::Link => Span::Link { href, spans },
                };
                self.emit_span(span);
            }
            FrameKind::Quote { blocks, pending } => {
                let mut blocks = blocks;
                let pending = trim_spans(pending);
                if has_content(&pending) {
                    blocks.push(Block::new(
                        BlockKind::Paragraph { spans: pending },
                        SourceKind::Raw,
                    ));
                }
                if !blocks.is_empty() {
                    self.emit_block(Block::new(BlockKind::Quote { blocks }, SourceKind::Native));
                }
            }
            FrameKind::ListItem {
                depth,
                task,
                mut blocks,
                pending,
                marker,
                deferred,
            } => {
                let pending = trim_spans(pending);
                if has_content(&pending) {
                    blocks.push(Block::new(
                        BlockKind::Paragraph { spans: pending },
                        SourceKind::Raw,
                    ));
                }
                blocks.extend(deferred);
                let item = ListItem {
                    depth,
                    task,
                    blocks,
                };
                if let Some(frame) = self
                    .stack
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame.kind, FrameKind::List { .. }))
                {
                    if let FrameKind::List { items, markers, .. } = &mut frame.kind {
                        items.push(item);
                        markers.push(marker.unwrap_or_default());
                    }
                } else {
                    for block in item.blocks {
                        self.emit_block(block);
                    }
                }
            }
            FrameKind::List {
                ordered,
                start,
                items,
                markers,
            } => {
                if !items.is_empty() {
                    let mut annotations = Annotations::new();
                    annotations.insert(
                        ANNOTATION_ORIGINAL_MARKER.to_owned(),
                        AnnotationValue::List(
                            markers.into_iter().map(AnnotationValue::Str).collect(),
                        ),
                    );
                    self.emit_block(Block::with_annotations(
                        BlockKind::List {
                            ordered,
                            start,
                            items,
                        },
                        SourceKind::Native,
                        annotations,
                    ));
                }
            }
            FrameKind::Cell {
                spans,
                align,
                colspan,
                rowspan,
            } => {
                let cell = RowCell {
                    spans: trim_spans(spans),
                    align,
                    colspan,
                    rowspan,
                };
                if let Some(frame) = self
                    .stack
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame.kind, FrameKind::Row { .. }))
                {
                    if let FrameKind::Row { cells, .. } = &mut frame.kind {
                        cells.push(cell);
                    }
                }
            }
            FrameKind::Row { cells } => self.finish_row(cells),
            FrameKind::Table => self.finish_table(),
            FrameKind::Skip | FrameKind::Opaque => {}
        }
    }

    fn finish_row(&mut self, cells: Vec<RowCell>) {
        let Some(mut table) = self.table.take() else {
            return;
        };
        let row = table.next_row;
        if table.header.is_empty() {
            // First `<tr>` is the header, and its effective colspan sum defines
            // the canonical width shared by every chunk of this table.
            let mut width = 0usize;
            for cell in &cells {
                width = width.saturating_add(cell.colspan);
                if width > MAX_COLUMNS {
                    self.fatal = Some(DecodeError::Format(FormatError::TableLimit(format!(
                        "HTML table has {width} columns, limit is {MAX_COLUMNS}"
                    ))));
                    self.table = Some(table);
                    return;
                }
            }
            if width == 0 {
                self.table = Some(table);
                return;
            }
            let mut header = vec![Span::Text(String::new()); width];
            let mut align = vec![Align::None; width];
            let mut col = 0usize;
            for cell in cells {
                if (cell.colspan > 1 || cell.rowspan > 1)
                    && !table.record_merged(row, col, cell.rowspan, cell.colspan)
                {
                    self.warnings.merged_overflow += 1;
                }
                header[col] = cell_span(cell.spans);
                for offset in 0..cell.colspan {
                    align[col + offset] = cell.align.clone();
                    if cell.rowspan > 1 {
                        table.rowspans.insert(col + offset, cell.rowspan - 1);
                    }
                }
                col += cell.colspan;
            }
            table.header = header;
            table.align = align;
            table.next_row = row + 1;
            self.table = Some(table);
            return;
        }

        let width = table.header.len();
        let mut slots: Vec<Vec<Span>> = vec![Vec::new(); width];
        let mut occupied = vec![false; width];
        // Columns still covered by a previous row's `rowspan` stay empty here.
        let active_cols: Vec<usize> = table.rowspans.keys().copied().collect();
        for col in active_cols {
            if col >= width {
                table.rowspans.remove(&col);
                continue;
            }
            let done = if let Some(remaining) = table.rowspans.get_mut(&col) {
                *remaining -= 1;
                *remaining == 0
            } else {
                true
            };
            if done {
                table.rowspans.remove(&col);
            }
            occupied[col] = true;
        }

        let mut col = 0usize;
        for cell in cells {
            while col < width && occupied[col] {
                col += 1;
            }
            if col >= width {
                let extra = span_text(&cell.spans);
                if !extra.is_empty() {
                    self.warnings.table_overflow += 1;
                    let last = slots.last_mut().expect("width > 0");
                    append_text(last, " ".to_owned());
                    append_text(last, extra);
                }
                continue;
            }
            let start = col;
            let colspan = cell.colspan.min(width - start);
            if (cell.colspan > 1 || cell.rowspan > 1)
                && !table.record_merged(row, start, cell.rowspan, colspan)
            {
                self.warnings.merged_overflow += 1;
            }
            slots[start] = vec![cell_span(cell.spans)];
            for offset in 0..colspan {
                occupied[start + offset] = true;
                if cell.rowspan > 1 {
                    table.rowspans.insert(start + offset, cell.rowspan - 1);
                }
            }
            col = start + colspan;
        }

        let normalized = slots.into_iter().map(cell_span).collect();
        table.next_row = row + 1;
        let flush = table.add_row(normalized);
        self.table = Some(table);
        if flush {
            self.emit_chunk(false);
        }
    }

    fn finish_table(&mut self) {
        let Some(mut table) = self.table.take() else {
            return;
        };
        if let Some(pending) = table.pending.take() {
            table.bytes += row_bytes(&pending);
            table.rows.push(pending);
        }
        if table.header.is_empty() {
            return;
        }
        self.table = Some(table);
        self.emit_chunk(true);
        self.table = None;
    }

    fn emit_chunk(&mut self, is_last: bool) {
        let Some(table) = self.table.as_mut() else {
            return;
        };
        let is_first = !table.emitted_any;
        table.emitted_any = true;
        table.bytes = 0;
        let chunk = TableChunk {
            table_id: table.id,
            source: SourceKind::Native,
            header: table.header.clone(),
            rows: std::mem::take(&mut table.rows),
            align: table.align.clone(),
            is_first,
            is_last,
            annotations: if table.merged.is_empty() {
                Annotations::new()
            } else {
                let mut annotations = Annotations::new();
                annotations.insert(
                    ANNOTATION_MERGED_CELLS.to_owned(),
                    AnnotationValue::List(std::mem::take(&mut table.merged)),
                );
                annotations
            },
        };
        self.events.push_back(Ok(IrEvent::TableChunk(chunk)));
    }

    fn push(&mut self, name: &str, kind: FrameKind) {
        self.stack.push(Frame {
            name: name.to_owned(),
            kind,
        });
    }

    fn in_pre_code(&self) -> bool {
        self.stack
            .iter()
            .any(|frame| matches!(frame.kind, FrameKind::Code { .. }))
    }

    fn list_depth(&self) -> usize {
        self.stack
            .iter()
            .filter(|frame| matches!(frame.kind, FrameKind::List { .. }))
            .count()
    }

    fn is_selected(&self) -> bool {
        self.selector.is_none() || self.selection_root.is_some()
    }

    fn emit_block(&mut self, block: Block) {
        if !self.is_selected()
            || self
                .stack
                .iter()
                .any(|frame| matches!(frame.kind, FrameKind::Skip))
        {
            return;
        }
        if let Some(frame) = self.stack.iter_mut().rev().find(|frame| {
            matches!(
                frame.kind,
                FrameKind::Quote { .. } | FrameKind::Block { .. } | FrameKind::ListItem { .. }
            )
        }) {
            match &mut frame.kind {
                FrameKind::Quote { blocks, .. } => blocks.push(block),
                FrameKind::Block { deferred, .. } | FrameKind::ListItem { deferred, .. } => {
                    deferred.push(block)
                }
                _ => {}
            }
            return;
        }
        self.events.push_back(Ok(IrEvent::Block(block)));
    }

    fn emit_span(&mut self, span: Span) {
        if !self.is_selected()
            || self
                .stack
                .iter()
                .any(|frame| matches!(frame.kind, FrameKind::Skip))
        {
            return;
        }
        if let Some(frame) = self
            .stack
            .iter_mut()
            .rev()
            .find(|frame| frame.kind.has_spans())
        {
            if let Some(spans) = frame.kind.spans_mut() {
                append_span(spans, span);
            }
        } else {
            append_span(&mut self.loose, span);
        }
    }

    fn push_text(&mut self, text: &str, raw: bool) {
        if !self.is_selected()
            || self.raw_suppressed.is_some()
            || self
                .stack
                .iter()
                .any(|frame| matches!(frame.kind, FrameKind::Skip))
        {
            return;
        }
        let preserve = raw
            || self.stack.iter().any(|frame| {
                matches!(frame.kind, FrameKind::Code { .. })
                    || matches!(
                        frame.kind,
                        FrameKind::Inline {
                            kind: InlineKind::Code,
                            ..
                        }
                    )
            });
        let normalized = if preserve {
            normalize_newlines(text)
        } else {
            normalize_text(text)
        };
        if normalized.is_empty() {
            return;
        }

        // Descendants of `<pre>` never push a `has_spans()` frame, so any
        // `FrameKind::Code` found here sits above every spans sink and wins.
        let code_index = self
            .stack
            .iter()
            .rposition(|frame| matches!(frame.kind, FrameKind::Code { .. }));
        let spans_index = self.stack.iter().rposition(|frame| frame.kind.has_spans());
        let target = match (code_index, spans_index) {
            (Some(code), Some(spans)) if code >= spans => Some(code),
            (Some(code), None) => Some(code),
            (_, spans) => spans,
        };

        if let Some(index) = target {
            if matches!(self.stack[index].kind, FrameKind::Code { .. }) {
                let current = match &mut self.stack[index].kind {
                    FrameKind::Code { text: sink, .. } => sink.len(),
                    _ => 0,
                };
                if current + normalized.len() > PARAGRAPH_MAX_BYTES && current > 0 {
                    let (lang, text) = match &mut self.stack[index].kind {
                        FrameKind::Code { lang, text } => (lang.clone(), std::mem::take(text)),
                        _ => (None, String::new()),
                    };
                    self.events.push_back(Ok(IrEvent::Block(Block::new(
                        BlockKind::CodeBlock { lang, text },
                        SourceKind::Native,
                    ))));
                }
                if let FrameKind::Code { text: sink, .. } = &mut self.stack[index].kind {
                    sink.push_str(&normalized);
                }
                return;
            }

            let mut consumed = 0usize;
            if let FrameKind::ListItem { task, marker, .. } = &mut self.stack[index].kind {
                if task.is_none() && marker.is_none() {
                    if let Some((done, length)) = task_marker(&normalized) {
                        *task = Some(done);
                        *marker = Some(normalized[..length].to_owned());
                        consumed = length;
                    }
                }
            }
            let addition = normalized[consumed..].to_owned();
            let spans = self.stack[index]
                .kind
                .spans_mut()
                .expect("spans sink was selected");
            if spans_bytes(spans) + addition.len() > PARAGRAPH_MAX_BYTES && !spans.is_empty() {
                let prior = trim_spans(std::mem::take(spans));
                if !prior.is_empty() {
                    self.events.push_back(Ok(IrEvent::Block(Block::new(
                        BlockKind::Paragraph { spans: prior },
                        SourceKind::Raw,
                    ))));
                }
            }
            let spans = self.stack[index]
                .kind
                .spans_mut()
                .expect("spans sink was selected");
            append_text(spans, addition);
        } else if !normalized.trim().is_empty() {
            if spans_bytes(&self.loose) + normalized.len() > PARAGRAPH_MAX_BYTES
                && !self.loose.is_empty()
            {
                let prior = trim_spans(std::mem::take(&mut self.loose));
                if !prior.is_empty() {
                    self.events.push_back(Ok(IrEvent::Block(Block::new(
                        BlockKind::Paragraph { spans: prior },
                        SourceKind::Raw,
                    ))));
                }
            }
            append_text(&mut self.loose, normalized);
        }
    }

    fn flush_loose(&mut self) {
        if self.loose.is_empty() {
            return;
        }
        let spans = trim_spans(std::mem::take(&mut self.loose));
        if has_content(&spans) {
            self.emit_block(Block::new(BlockKind::Paragraph { spans }, SourceKind::Raw));
        }
    }

    fn finish(&mut self) {
        while !self.stack.is_empty() {
            self.close_top();
        }
        self.flush_loose();
        if self.table.is_some() {
            self.finish_table();
        }
        if self.selector.is_some() && !self.matched_any {
            tracing::warn!(
                target: "oryamd_decoders::html",
                "HTML selector matched no elements"
            );
        }
        self.warnings.emit();
    }
}

struct HtmlSink {
    state: std::cell::RefCell<ParserState>,
}

impl TokenSink for HtmlSink {
    type Handle = ();

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<Self::Handle> {
        self.state.borrow_mut().process(token)
    }

    fn end(&self) {
        self.state.borrow_mut().finish();
    }
}

thread_local! {
    /// Holds the `!Send` `html5ever` tokenizer for a single-threaded pipeline.
    static LOCAL_HTML_ITER: std::cell::RefCell<Option<HtmlIter>> =
        const { std::cell::RefCell::new(None) };
}

/// `Send` handle driving an [`HtmlIter`] stored in the calling thread's TLS.
///
/// `html5ever::tokenizer::Tokenizer` contains non-atomic `StrTendril`s and is
/// therefore `!Send`, while [`IrStream`] requires `Send`. With `threads == 1`
/// the pipeline consumes the stream on the calling thread, so the tokenizer
/// can live in TLS rather than a spawned worker thread. The slot is cleared on
/// exhaustion or `Drop` so no state leaks into a later conversion.
struct HtmlLocalStream {
    owner: std::thread::ThreadId,
    active: bool,
}

impl HtmlLocalStream {
    fn new(iter: HtmlIter) -> Self {
        let owner = std::thread::current().id();
        LOCAL_HTML_ITER.with(|slot| {
            let mut slot = slot.borrow_mut();
            assert!(
                slot.is_none(),
                "nested single-threaded HTML streams on the same thread are unsupported"
            );
            *slot = Some(iter);
        });
        Self {
            owner,
            active: true,
        }
    }
}

impl Iterator for HtmlLocalStream {
    type Item = Result<IrEvent, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        assert_eq!(
            std::thread::current().id(),
            self.owner,
            "single-threaded HTML stream must be consumed on its creating thread"
        );
        if !self.active {
            return None;
        }
        LOCAL_HTML_ITER.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let event = borrow.as_mut().and_then(|iter| iter.next());
            if event.is_none() {
                *borrow = None;
                self.active = false;
            }
            event
        })
    }
}

impl Drop for HtmlLocalStream {
    fn drop(&mut self) {
        if self.owner == std::thread::current().id() && self.active {
            LOCAL_HTML_ITER.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }
}

/// Pull-driven tokenizer worker used when `threads > 1`: the `!Send`
/// `HtmlIter` stays on this thread while the caller requests one event at a
/// time through bounded channels.
struct HtmlStream {
    requests: std::sync::mpsc::Sender<()>,
    responses: std::sync::mpsc::Receiver<Option<Result<IrEvent, DecodeError>>>,
    finished: bool,
}

impl HtmlStream {
    fn new(parts: HtmlIterParts) -> Result<Self, DecodeError> {
        let (requests, request_rx) = std::sync::mpsc::channel::<()>();
        let (response_tx, responses) =
            std::sync::mpsc::channel::<Option<Result<IrEvent, DecodeError>>>();
        std::thread::Builder::new()
            .name("oryamd-html-tokenizer".to_owned())
            .spawn(move || {
                let mut iter = parts.into_iter();
                while request_rx.recv().is_ok() {
                    let event = iter.next();
                    let exhausted = event.is_none();
                    if response_tx.send(event).is_err() || exhausted {
                        break;
                    }
                }
            })
            .map_err(|error| DecodeError::Io(IoError::from(error)))?;
        Ok(Self {
            requests,
            responses,
            finished: false,
        })
    }
}

impl Iterator for HtmlStream {
    type Item = Result<IrEvent, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        if self.requests.send(()).is_err() {
            self.finished = true;
            return None;
        }
        match self.responses.recv() {
            Ok(Some(event)) => Some(event),
            Ok(None) | Err(_) => {
                self.finished = true;
                None
            }
        }
    }
}

struct HtmlIter {
    reader: Box<dyn Read + Send>,
    tokenizer: Tokenizer<HtmlSink>,
    queue: BufferQueue,
    buf: Vec<u8>,
    carry: Vec<u8>,
    eof: bool,
    finished: bool,
    fatal: Option<DecodeError>,
}

impl HtmlIter {
    fn read_next(&mut self) -> io::Result<Option<String>> {
        let count = self.reader.read(&mut self.buf)?;
        if count == 0 {
            if self.carry.is_empty() {
                return Ok(None);
            }
            let tail = std::mem::take(&mut self.carry);
            return Ok(Some(String::from_utf8_lossy(&tail).into_owned()));
        }
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(&self.buf[..count]);
        Ok(Some(decode_utf8_chunk(data, &mut self.carry)))
    }
}

impl Iterator for HtmlIter {
    type Item = Result<IrEvent, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(error) = self.fatal.take() {
            self.finished = true;
            return Some(Err(error));
        }
        loop {
            if let Some(event) = self.tokenizer.sink.state.borrow_mut().events.pop_front() {
                return Some(event);
            }
            if let Some(error) = self.tokenizer.sink.state.borrow_mut().fatal.take() {
                self.finished = true;
                return Some(Err(error));
            }
            if self.finished {
                return None;
            }
            if self.eof {
                self.tokenizer.end();
                self.finished = true;
                continue;
            }
            match self.read_next() {
                Ok(Some(text)) => {
                    self.queue.push_back(StrTendril::from_slice(&text));
                    let _ = self.tokenizer.feed(&self.queue);
                }
                Ok(None) => self.eof = true,
                Err(error) => self.fatal = Some(DecodeError::Io(IoError::from(error))),
            }
        }
    }
}

fn decode_utf8_chunk(bytes: Vec<u8>, carry: &mut Vec<u8>) -> String {
    let mut data = bytes;
    loop {
        match String::from_utf8(data) {
            Ok(text) => return text,
            Err(error) => {
                let problem = error.utf8_error();
                let valid = problem.valid_up_to();
                match problem.error_len() {
                    None => {
                        let raw = error.into_bytes();
                        *carry = raw[valid..].to_vec();
                        return String::from_utf8(raw[..valid].to_vec()).unwrap_or_default();
                    }
                    Some(length) => {
                        let mut raw = error.into_bytes();
                        raw.splice(valid..valid + length, "\u{FFFD}".bytes());
                        data = raw;
                    }
                }
            }
        }
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn normalize_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    if text.chars().all(|ch| ch.is_ascii_whitespace()) {
        return " ".to_owned();
    }
    let mut out = String::with_capacity(text.len());
    for ch in normalize_newlines(text).chars() {
        if ch.is_ascii_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// HTML void elements: they have no end tag and never push a frame.
fn is_void(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Tokenizer raw-data state for elements whose raw text is not markup.
fn raw_kind(name: &str) -> Option<RawKind> {
    match name {
        "script" => Some(RawKind::ScriptData),
        "style" => Some(RawKind::Rawtext),
        "title" | "textarea" => Some(RawKind::Rcdata),
        _ => None,
    }
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "h1" | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "p"
            | "div"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "pre"
            | "table"
            | "thead"
            | "tbody"
            | "tr"
            | "th"
            | "td"
            | "hr"
            | "img"
            | "br"
            | "script"
            | "style"
            | "head"
            | "body"
            | "section"
            | "article"
    )
}

fn task_marker(text: &str) -> Option<(bool, usize)> {
    let bytes = text.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'[' || bytes[2] != b']' {
        return None;
    }
    match bytes[1] {
        b' ' => Some((false, 3)),
        b'x' | b'X' => Some((true, 3)),
        _ => None,
    }
}

fn language_from_class(attrs: &[(String, String)]) -> Option<String> {
    attr(attrs, "class")?
        .split_ascii_whitespace()
        .find_map(|token| token.strip_prefix("language-").map(str::to_owned))
}

fn parse_align(attrs: &[(String, String)]) -> Align {
    for (key, value) in attrs {
        if key.eq_ignore_ascii_case("align") {
            match value.trim().to_ascii_lowercase().as_str() {
                "left" => return Align::Left,
                "center" => return Align::Center,
                "right" => return Align::Right,
                _ => {}
            }
        }
        if key.eq_ignore_ascii_case("style") {
            if let Some(position) = value.find("text-align") {
                let tail = &value[position + "text-align".len()..];
                let tail = tail.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ':');
                let token = tail
                    .split(|c: char| c == ';' || c.is_ascii_whitespace())
                    .next()
                    .unwrap_or("");
                match token.to_ascii_lowercase().as_str() {
                    "left" => return Align::Left,
                    "center" => return Align::Center,
                    "right" => return Align::Right,
                    _ => {}
                }
            }
        }
    }
    Align::None
}

fn append_text(spans: &mut Vec<Span>, text: String) {
    if text.is_empty() {
        return;
    }
    if let Some(Span::Text(existing)) = spans.last_mut() {
        existing.push_str(&text);
    } else {
        spans.push(Span::Text(text));
    }
}

fn append_span(spans: &mut Vec<Span>, span: Span) {
    match (spans.last_mut(), span) {
        (Some(Span::Text(existing)), Span::Text(text)) => existing.push_str(&text),
        (_, other) => spans.push(other),
    }
}

fn trim_spans(mut spans: Vec<Span>) -> Vec<Span> {
    if let Some(Span::Text(text)) = spans.last_mut() {
        let length = text.trim_end_matches(char::is_whitespace).len();
        text.truncate(length);
    }
    if let Some(Span::Text(text)) = spans.first_mut() {
        *text = text.trim_start_matches(char::is_whitespace).to_owned();
    }
    spans.retain(|span| !matches!(span, Span::Text(text) if text.is_empty()));
    spans
}

fn span_text(spans: &[Span]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            Span::Text(text) | Span::Code(text) => out.push_str(text),
            Span::Bold(children) | Span::Italic(children) => out.push_str(&span_text(children)),
            Span::Link {
                spans: children, ..
            } => out.push_str(&span_text(children)),
        }
    }
    out
}

fn has_content(spans: &[Span]) -> bool {
    !spans.is_empty() && span_text(spans).chars().any(|ch| !ch.is_whitespace())
}

fn spans_bytes(spans: &[Span]) -> usize {
    spans
        .iter()
        .map(|span| match span {
            Span::Text(text) | Span::Code(text) => text.len(),
            _ => 0,
        })
        .sum()
}

/// Collapses the spans of one HTML cell into the single `Span` required by
/// `TableChunk`. A lone inline span keeps its markup; several inline spans are
/// flattened into plain text so that no cell can split into extra columns and
/// no character is lost.
fn cell_span(spans: Vec<Span>) -> Span {
    let mut spans = trim_spans(spans);
    match spans.len() {
        0 => Span::Text(String::new()),
        1 => spans.pop().expect("one span"),
        _ => Span::Text(span_text(&spans)),
    }
}

fn row_bytes(row: &[Span]) -> usize {
    span_text(row).len()
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    use oryamd_core::{render, BlockKind, EncodingChoice, IrStream, TableChunkValidator};
    use proptest::prelude::*;
    use tempfile::NamedTempFile;

    use super::*;
    use crate::Decoder;

    fn decode_html(html: &str) -> Vec<IrEvent> {
        decode_html_with(html, &DecodeCfg::default()).expect("decode")
    }

    fn decode_html_with(html: &str, cfg: &DecodeCfg) -> Result<Vec<IrEvent>, DecodeError> {
        let source = ByteSource::from_cursor(html.as_bytes().to_vec());
        HtmlDecoder::new()
            .decode(source, cfg)
            .and_then(|stream| stream.collect())
    }

    fn decode_bytes(bytes: Vec<u8>, cfg: &DecodeCfg) -> Result<Vec<IrEvent>, DecodeError> {
        HtmlDecoder::new()
            .decode(ByteSource::from_cursor(bytes), cfg)
            .and_then(|stream| stream.collect())
    }

    fn rendered(html: &str) -> String {
        render_events(decode_html(html))
    }

    fn render_events(events: Vec<IrEvent>) -> String {
        let stream: IrStream = Box::new(events.into_iter().map(Ok::<_, DecodeError>));
        let mut output = Vec::new();
        render(stream, &mut output).expect("render");
        String::from_utf8(output).expect("utf8")
    }

    fn blocks(events: &[IrEvent]) -> Vec<&Block> {
        events
            .iter()
            .filter_map(|event| match event {
                IrEvent::Block(block) => Some(block),
                _ => None,
            })
            .collect()
    }

    fn chunks(events: &[IrEvent]) -> Vec<&TableChunk> {
        events
            .iter()
            .filter_map(|event| match event {
                IrEvent::TableChunk(chunk) => Some(chunk),
                _ => None,
            })
            .collect()
    }

    /// Runs the tokenizer on the current thread so a thread-local tracing
    /// subscriber can observe aggregated warnings.
    fn decode_html_sync(html: &str) -> Vec<IrEvent> {
        let cfg = DecodeCfg::default();
        let state = ParserState::new(None, cfg.table_chunk_rows, cfg.table_chunk_bytes);
        let sink = HtmlSink {
            state: std::cell::RefCell::new(state),
        };
        let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
        let queue = BufferQueue::default();
        queue.push_back(StrTendril::from_slice(html));
        let _ = tokenizer.feed(&queue);
        tokenizer.end();
        let events = std::mem::take(&mut tokenizer.sink.state.borrow_mut().events)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .expect("sync decode");
        events
    }

    struct WarnCounter(Arc<AtomicUsize>);

    impl tracing::Subscriber for WarnCounter {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn assert_chunk_protocol(events: &[IrEvent], expected_rows: usize, expected_width: usize) {
        let mut validator = TableChunkValidator::new();
        let mut rows = 0;
        let mut first = 0;
        let mut last = 0;
        for event in events {
            validator.validate(event).expect("valid chunk protocol");
            if let IrEvent::TableChunk(chunk) = event {
                first += usize::from(chunk.is_first);
                last += usize::from(chunk.is_last);
                assert_eq!(chunk.header.len(), expected_width);
                assert_eq!(chunk.align.len(), expected_width);
                for row in &chunk.rows {
                    assert_eq!(row.len(), expected_width);
                }
                rows += chunk.rows.len();
            }
        }
        validator.finish().expect("closed table");
        assert_eq!(first, 1);
        assert_eq!(last, 1);
        assert_eq!(rows, expected_rows);
    }

    fn is_subsequence(needle: &str, haystack: &str) -> bool {
        let mut rest = haystack.chars();
        needle
            .chars()
            .all(|ch| rest.any(|candidate| candidate == ch))
    }

    /// Records the thread performing every read so the test can prove that
    /// decoding happens lazily in the caller's thread with no background worker.
    struct ThreadCheckReader {
        expected: std::thread::ThreadId,
        other_thread: Arc<AtomicBool>,
        inner: io::Cursor<Vec<u8>>,
    }

    impl Read for ThreadCheckReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if std::thread::current().id() != self.expected {
                self.other_thread.store(true, Ordering::SeqCst);
            }
            self.inner.read(buf)
        }
    }

    #[test]
    fn single_threaded_decode_is_lazy_and_never_spawns_a_background_thread() {
        let caller = std::thread::current().id();
        let other_thread = Arc::new(AtomicBool::new(false));
        let reader = ThreadCheckReader {
            expected: caller,
            other_thread: Arc::clone(&other_thread),
            inner: io::Cursor::new(b"<h1>Title</h1><p>body</p>".to_vec()),
        };
        let source = ByteSource::from_reader(Box::new(reader), 4096);
        let stream = HtmlDecoder::single_threaded()
            .decode(source, &DecodeCfg::default())
            .expect("decode");
        assert!(!other_thread.load(Ordering::SeqCst));
        let events: Vec<IrEvent> = stream.collect::<Result<_, _>>().expect("stream");
        assert!(!other_thread.load(Ordering::SeqCst));
        assert_eq!(render_events(events), "# Title\n\nbody\n");
    }

    #[test]
    fn sniff_matches_extension_and_content() {
        let decoder = HtmlDecoder::new();
        assert!(decoder.sniff(b"<!doctype html><html><body>x</body></html>", Some("txt")));
        assert!(decoder.sniff(b"  <H1>Title</H1>", None));
        assert!(decoder.sniff(b"<table><tr><td>x</td></tr></table>", Some("csv")));
        assert!(decoder.sniff(b"plain text", Some("html")));
        assert!(!decoder.sniff(b"plain text", Some("txt")));
        assert!(!decoder.sniff(b"a,b\nc,d\n", Some("html")));
    }

    #[test]
    fn empty_and_whitespace_input_yield_no_events() {
        assert!(decode_html("").is_empty());
        assert!(decode_html("   \n\t  ").is_empty());
        assert!(rendered("").is_empty());
    }

    #[test]
    fn headings_paragraphs_and_source_kinds() {
        let events = decode_html(
            "<h1>Title</h1><h6>Small</h6><p>Hello <strong>world</strong>.</p>\
             <div>Loose</div>tail",
        );
        let blocks = blocks(&events);
        assert_eq!(blocks.len(), 5);
        assert_eq!(
            blocks[0].kind,
            BlockKind::Heading {
                level: 1,
                spans: vec![Span::Text("Title".into())],
            }
        );
        assert_eq!(blocks[0].source, SourceKind::Native);
        assert_eq!(
            blocks[1].kind,
            BlockKind::Heading {
                level: 6,
                spans: vec![Span::Text("Small".into())],
            }
        );
        assert_eq!(blocks[2].source, SourceKind::Native);
        assert_eq!(
            span_text(&match &blocks[2].kind {
                BlockKind::Paragraph { spans } => spans.clone(),
                other => panic!("expected paragraph, got {other:?}"),
            }),
            "Hello world."
        );
        assert_eq!(blocks[3].source, SourceKind::Raw);
        assert_eq!(blocks[4].source, SourceKind::Raw);
    }

    #[test]
    fn inline_spans_entities_and_relative_links() {
        let events = decode_html(
            "<p>A &amp; <b>bold</b> <em>it</em> <code>x=y</code> \
             <a href=\"/rel?a=1&amp;b=2\">link</a></p>",
        );
        let blocks = blocks(&events);
        let spans = match &blocks[0].kind {
            BlockKind::Paragraph { spans } => spans,
            other => panic!("expected paragraph, got {other:?}"),
        };
        assert_eq!(
            spans,
            &vec![
                Span::Text("A & ".into()),
                Span::Bold(vec![Span::Text("bold".into())]),
                Span::Text(" ".into()),
                Span::Italic(vec![Span::Text("it".into())]),
                Span::Text(" ".into()),
                Span::Code("x=y".into()),
                Span::Text(" ".into()),
                Span::Link {
                    href: "/rel?a=1&b=2".into(),
                    spans: vec![Span::Text("link".into())],
                },
            ]
        );
        let entity_output = rendered("<p>&lt;tag&gt; &quot;q&quot; &#65;</p>");
        assert!(
            entity_output.contains("tag")
                && entity_output.contains("\"q\"")
                && entity_output.contains('A'),
            "entities missing from {entity_output:?}"
        );
    }

    #[test]
    fn images_rules_and_line_breaks() {
        let events = decode_html(
            "<hr><img src=\"a.png\" alt=\"pic\"><img src=\"b.png\">\
             <p>line1<br>line2</p>",
        );
        let blocks = blocks(&events);
        assert_eq!(blocks[0].kind, BlockKind::Rule);
        assert_eq!(
            blocks[1].kind,
            BlockKind::Image {
                src: "a.png".into(),
                alt: "pic".into(),
            }
        );
        assert_eq!(
            blocks[2].kind,
            BlockKind::Image {
                src: "b.png".into(),
                alt: String::new(),
            }
        );
        assert_eq!(
            blocks[3].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Text("line1\nline2".into())],
            }
        );
    }

    #[test]
    fn nested_lists_and_task_markers() {
        let events = decode_html(
            "<ul><li>[x] done</li><li>todo<ul><li>nested</li></ul></li></ul>\
             <ol start=\"3\"><li>third</li></ol>",
        );
        let blocks = blocks(&events);
        assert_eq!(blocks.len(), 2);
        let outer = match &blocks[0].kind {
            BlockKind::List { items, .. } => items,
            other => panic!("expected list, got {other:?}"),
        };
        assert_eq!(outer.len(), 2);
        assert_eq!(outer[0].task, Some(true));
        assert_eq!(outer[1].task, None);
        assert_eq!(outer[0].depth, 0);
        let markers = blocks[0].annotations.get(ANNOTATION_ORIGINAL_MARKER);
        assert_eq!(
            markers,
            Some(&AnnotationValue::List(vec![
                AnnotationValue::Str("[x]".into()),
                AnnotationValue::Str(String::new()),
            ]))
        );
        let nested = match &outer[1].blocks[1].kind {
            BlockKind::List { items, .. } => items,
            other => panic!("expected nested list, got {other:?}"),
        };
        assert_eq!(nested[0].depth, 1);
        assert_eq!(nested[0].blocks.len(), 1);
        match &blocks[1].kind {
            BlockKind::List { ordered, start, .. } => {
                assert!(*ordered);
                assert_eq!(*start, 3);
            }
            other => panic!("expected ordered list, got {other:?}"),
        }
        assert_eq!(
            rendered("<ul><li>[x] done</li><li>todo<ul><li>nested</li></ul></li></ul>"),
            "- [x] done\n- todo\n  - nested\n"
        );
    }

    #[test]
    fn code_blocks_preserve_whitespace_language_and_backticks() {
        let events = decode_html(
            "<pre class=\"language-rust\">  let x = 1;\n```\n  indented\n</pre><code>inline</code>",
        );
        let blocks = blocks(&events);
        assert_eq!(
            blocks[0].kind,
            BlockKind::CodeBlock {
                lang: Some("rust".into()),
                text: "  let x = 1;\n```\n  indented\n".into(),
            }
        );
        assert_eq!(blocks[0].source, SourceKind::Native);
        assert_eq!(
            blocks[1].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Code("inline".into())],
            }
        );
        let output = rendered("<pre>```\ntext\n</pre>");
        assert!(output.starts_with("````\n"));
        assert!(output.contains("```\ntext"));
    }

    #[test]
    fn pre_with_nested_code_uses_inner_language_and_emits_code_block() {
        let html =
            "<pre><code class=\"language-rust\">fn main() {\n    let x = 1;\n}\n</code></pre>\
                    <p>After code.</p>";
        let events = decode_html(html);
        let emitted = blocks(&events);
        assert_eq!(emitted.len(), 2);
        assert_eq!(
            emitted[0].kind,
            BlockKind::CodeBlock {
                lang: Some("rust".into()),
                text: "fn main() {\n    let x = 1;\n}\n".into(),
            }
        );
        assert_eq!(emitted[0].source, SourceKind::Native);
        let output = rendered(html);
        assert!(
            output.starts_with("```rust\nfn main() {\n    let x = 1;\n}\n```\n"),
            "unexpected output: {output:?}"
        );
        assert!(
            output.ends_with("After code.\n"),
            "unexpected output: {output:?}"
        );

        let events = decode_html(
            "<pre class=\"language-python\"><code class=\"language-rust\">x</code></pre>",
        );
        assert_eq!(
            blocks(&events)[0].kind,
            BlockKind::CodeBlock {
                lang: Some("rust".into()),
                text: "x".into(),
            }
        );
        let events = decode_html("<pre class=\"language-python\"><code>x</code></pre>");
        assert_eq!(
            blocks(&events)[0].kind,
            BlockKind::CodeBlock {
                lang: Some("python".into()),
                text: "x".into(),
            }
        );
    }

    #[test]
    fn pre_nested_markup_keeps_all_text_in_single_code_block() {
        for (html, expected) in [
            (
                "<pre>a <b>b</b> <span>c</span> <custom>d</custom></pre>",
                "a b c d",
            ),
            ("<pre>a <code>b</code> <i>c</i></pre>", "a b c"),
            ("<pre>a<br>b</pre>", "a\nb"),
            ("<pre>a <script>x < y</script> b</pre>", "a x < y b"),
        ] {
            let events = decode_html(html);
            let blocks = blocks(&events);
            assert_eq!(blocks.len(), 1, "unexpected split for {html:?}: {blocks:?}");
            assert_eq!(
                blocks[0].kind,
                BlockKind::CodeBlock {
                    lang: None,
                    text: expected.into(),
                },
                "lost or split text for {html:?}"
            );
        }
    }

    #[test]
    fn inline_code_preserves_spaces_tabs_and_newlines() {
        let events = decode_html("<p><code>a  b\tc\nd</code></p>");
        assert_eq!(
            paragraph_spans(&events),
            vec![Span::Code("a  b\tc\nd".into())]
        );
        let output = rendered("<p><code>a  b\tc\nd</code></p>");
        assert!(
            output.contains("`a  b\tc\nd`"),
            "unexpected output: {output:?}"
        );

        let events = decode_html("<p><code>a  b\r\nc\rd</code></p>");
        assert_eq!(
            paragraph_spans(&events),
            vec![Span::Code("a  b\nc\nd".into())]
        );
    }

    #[test]
    fn empty_pre_emits_no_code_block() {
        assert!(decode_html("<pre></pre>").is_empty());
        let events = decode_html("<pre></pre><p>after</p>");
        let blocks = blocks(&events);
        assert_eq!(blocks.len(), 1);
        assert_eq!(paragraph_spans(&events), vec![Span::Text("after".into())]);
    }

    #[test]
    fn table_with_th_align_and_merged_cells() {
        let events = decode_html(
            "<table><thead><tr><th align=\"left\">A</th>\
             <th style=\"text-align: center;\">B</th></tr></thead>\
             <tbody><tr><td colspan=\"2\" rowspan=\"2\">merged</td></tr></tbody></table>",
        );
        let chunks = chunks(&events);
        assert_eq!(chunks.len(), 1);
        let chunk = chunks[0];
        assert!(chunk.is_first && chunk.is_last);
        assert_eq!(chunk.table_id, 0);
        assert_eq!(chunk.source, SourceKind::Native);
        assert_eq!(chunk.align, [Align::Left, Align::Center]);
        assert_eq!(span_text(&chunk.header), "AB");
        assert_eq!(
            chunk.annotations.get(ANNOTATION_MERGED_CELLS),
            Some(&AnnotationValue::List(vec![AnnotationValue::List(vec![
                AnnotationValue::Int(1),
                AnnotationValue::Int(0),
                AnnotationValue::Int(2),
                AnnotationValue::Int(2),
            ])]))
        );
        chunk.validate().expect("valid chunk");
        assert_eq!(
            render_events(events),
            "| A | B |\n| :--- | :---: |\n| merged |  |\n"
        );
    }

    #[test]
    fn table_without_th_promotes_first_row_and_keeps_all_text() {
        let html = "<table><tr><td>one</td><td>two</td></tr>\
                    <tr><td>three</td><td>four</td></tr></table>";
        let events = decode_html(html);
        let chunk = chunks(&events)[0];
        assert_eq!(span_text(&chunk.header), "onetwo");
        assert_eq!(chunk.rows.len(), 1);
        assert_eq!(span_text(&chunk.rows[0]), "threefour");
        let output = rendered(html);
        for word in ["one", "two", "three", "four"] {
            assert!(output.contains(word), "{word} missing from {output:?}");
        }
    }

    #[test]
    fn multiple_chunks_render_as_one_table() {
        let cfg = DecodeCfg {
            table_chunk_rows: 2,
            ..DecodeCfg::default()
        };
        let html = "<table><tr><th>h1</th><th>h2</th></tr>\
                    <tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr>\
                    <tr><td>e</td><td>f</td></tr></table>";
        let events = decode_html_with(html, &cfg).expect("decode");
        let chunks = chunks(&events);
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].is_first && !chunks[0].is_last);
        assert!(!chunks[1].is_first && chunks[1].is_last);
        for chunk in &chunks {
            assert_eq!(chunk.table_id, 0);
            assert_eq!(chunk.header.len(), 2);
            assert_eq!(chunk.align.len(), 2);
            chunk.validate().expect("valid chunk");
        }
        assert_eq!(render_events(events), rendered(html));
        assert_eq!(
            rendered(html),
            "| h1 | h2 |\n| --- | --- |\n| a | b |\n| c | d |\n| e | f |\n"
        );
    }

    #[test]
    fn byte_limit_and_second_table_assign_monotonic_ids() {
        let cfg = DecodeCfg {
            table_chunk_bytes: 4,
            ..DecodeCfg::default()
        };
        let html = "<table><tr><th>a</th><th>b</th></tr>\
                    <tr><td>aa</td><td>bb</td></tr><tr><td>cc</td><td>dd</td></tr>\
                    </table><table><tr><th>x</th></tr><tr><td>y</td></tr></table>";
        let events = decode_html_with(html, &cfg).expect("decode");
        let chunks = chunks(&events);
        assert!(chunks.len() >= 3);
        let ids = chunks
            .iter()
            .map(|chunk| chunk.table_id)
            .collect::<Vec<_>>();
        assert_eq!(ids[0], 0);
        assert_eq!(ids.last(), Some(&1));
        assert!(chunks.iter().filter(|chunk| chunk.is_first).count() == 2);
        assert!(chunks.iter().filter(|chunk| chunk.is_last).count() == 2);
    }

    #[test]
    fn table_cell_inline_markup_stays_one_column() {
        let html = "<table><tr><th>A</th><th>B</th></tr>\
                    <tr><td>foo <b>bar</b></td><td>baz</td></tr>\
                    <tr><td><b>bold</b></td><td><a href=\"u\">link</a></td></tr></table>";
        let events = decode_html(html);
        let chunks = chunks(&events);
        assert_eq!(chunks.len(), 1);
        let chunk = chunks[0];
        assert_eq!(chunk.header.len(), 2);
        assert_eq!(chunk.rows.len(), 2);
        assert_eq!(
            chunk.rows[0],
            vec![Span::Text("foo bar".into()), Span::Text("baz".into())]
        );
        assert_eq!(
            chunk.rows[1],
            vec![
                Span::Bold(vec![Span::Text("bold".into())]),
                Span::Link {
                    href: "u".into(),
                    spans: vec![Span::Text("link".into())],
                }
            ]
        );
        chunk.validate().expect("valid chunk");
        assert_eq!(
            render_events(events),
            "| A | B |\n| --- | --- |\n| foo bar | baz |\n| **bold** | [link](u) |\n"
        );
    }

    #[test]
    fn header_colspan_defines_canonical_width_and_align() {
        let html = "<table><tr><th colspan=\"2\" align=\"center\">AB</th><th>C</th></tr>\
                    <tr><td>1</td><td>2</td><td>3</td></tr></table>";
        let events = decode_html(html);
        let chunk = chunks(&events)[0];
        assert_eq!(
            chunk.header,
            vec![
                Span::Text("AB".into()),
                Span::Text(String::new()),
                Span::Text("C".into())
            ]
        );
        assert_eq!(chunk.align, [Align::Center, Align::Center, Align::None]);
        assert_eq!(
            chunk.annotations.get(ANNOTATION_MERGED_CELLS),
            Some(&AnnotationValue::List(vec![AnnotationValue::List(vec![
                AnnotationValue::Int(0),
                AnnotationValue::Int(0),
                AnnotationValue::Int(1),
                AnnotationValue::Int(2),
            ])]))
        );
        assert_eq!(
            render_events(events),
            "| AB |  | C |\n| :---: | :---: | --- |\n| 1 | 2 | 3 |\n"
        );
    }

    #[test]
    fn colspan_and_rowspan_use_effective_columns_and_do_not_duplicate() {
        let html = "<table><tr><th>A</th><th>B</th><th>C</th></tr>\
                    <tr><td colspan=\"2\">x <i>y</i></td><td>z</td></tr>\
                    <tr><td rowspan=\"2\">keep</td><td>b1</td><td>c1</td></tr>\
                    <tr><td>b2</td><td>c2</td></tr></table>";
        let events = decode_html(html);
        let chunk = chunks(&events)[0];
        assert_eq!(chunk.rows.len(), 3);
        assert_eq!(span_text(&chunk.header), "ABC");
        assert_eq!(span_text(&chunk.rows[0]), "x yz");
        assert_eq!(span_text(&chunk.rows[1]), "keepb1c1");
        assert_eq!(span_text(&chunk.rows[2]), "b2c2");
        assert_eq!(
            chunk.annotations.get(ANNOTATION_MERGED_CELLS),
            Some(&AnnotationValue::List(vec![
                AnnotationValue::List(vec![
                    AnnotationValue::Int(1),
                    AnnotationValue::Int(0),
                    AnnotationValue::Int(1),
                    AnnotationValue::Int(2),
                ]),
                AnnotationValue::List(vec![
                    AnnotationValue::Int(2),
                    AnnotationValue::Int(0),
                    AnnotationValue::Int(2),
                    AnnotationValue::Int(1),
                ]),
            ]))
        );
        chunk.validate().expect("valid chunk");
        let output = render_events(events);
        assert_eq!(
            output,
            "| A | B | C |\n| --- | --- | --- |\n\
             | x y |  | z |\n| keep | b1 | c1 |\n|  | b2 | c2 |\n"
        );
        assert!(is_subsequence("xyzkeepb1c1b2c2", &output));
    }

    #[test]
    fn overlong_row_folds_extra_cells_into_last_column_with_warn() {
        let html = "<table><tr><th>A</th><th>B</th></tr>\
                    <tr><td>p</td><td>q</td><td>r</td><td>s</td></tr></table>";
        let warnings = Arc::new(AtomicUsize::new(0));
        let subscriber = WarnCounter(Arc::clone(&warnings));
        let events = tracing::subscriber::with_default(subscriber, || decode_html_sync(html));
        let chunk = chunks(&events)[0];
        assert_eq!(chunk.rows.len(), 1);
        assert_eq!(
            chunk.rows[0],
            vec![Span::Text("p".into()), Span::Text("q r s".into())]
        );
        chunk.validate().expect("valid chunk");
        let output = render_events(events);
        assert_eq!(output, "| A | B |\n| --- | --- |\n| p | q r s |\n");
        assert!(is_subsequence("pqrs", &output));
        assert!(warnings.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn header_policy_first_tr_wins_regardless_of_thead_or_th() {
        for html in [
            "<table><thead><tr><th>H1</th><th>H2</th></tr></thead>\
             <tbody><tr><td>a</td><td>b</td></tr></tbody></table>",
            "<table><tr><td>H1</td><td>H2</td></tr><tr><td>a</td><td>b</td></tr></table>",
            "<table><tr><th>H1</th><th>H2</th></tr><tr><td>a</td><td>b</td></tr></table>",
        ] {
            let events = decode_html(html);
            let chunk = chunks(&events)[0];
            assert_eq!(span_text(&chunk.header), "H1H2");
            assert_eq!(chunk.align, [Align::None, Align::None]);
            assert_eq!(chunk.rows.len(), 1);
            assert_eq!(chunk.rows[0].len(), 2);
            chunk.validate().expect("valid chunk");
            assert_eq!(
                render_events(events),
                "| H1 | H2 |\n| --- | --- |\n| a | b |\n"
            );
        }
    }

    #[test]
    fn row_and_byte_limits_apply_only_to_the_current_chunk() {
        let html = "<table><tr><th>h1</th><th>h2</th></tr>\
                    <tr><td>a1</td><td>b1</td></tr><tr><td>a2</td><td>b2</td></tr>\
                    <tr><td>a3</td><td>b3</td></tr><tr><td>a4</td><td>b4</td></tr>\
                    <tr><td>a5</td><td>b5</td></tr><tr><td>a6</td><td>b6</td></tr>\
                    <tr><td>a7</td><td>b7</td></tr></table>";
        let by_rows = DecodeCfg {
            table_chunk_rows: 2,
            ..DecodeCfg::default()
        };
        let events = decode_html_with(html, &by_rows).expect("decode");
        assert_eq!(chunks(&events).len(), 4);
        for chunk in chunks(&events) {
            assert!(chunk.rows.len() <= 2);
        }
        assert_eq!(render_events(events.clone()), rendered(html));
        assert_chunk_protocol(&events, 7, 2);

        let by_bytes = DecodeCfg {
            table_chunk_bytes: 4,
            ..DecodeCfg::default()
        };
        let events = decode_html_with(html, &by_bytes).expect("decode");
        assert!(chunks(&events).len() >= 3);
        for chunk in chunks(&events) {
            for row in &chunk.rows {
                assert!(row_bytes(row) <= 4);
            }
        }
        assert_eq!(render_events(events.clone()), rendered(html));
        assert_chunk_protocol(&events, 7, 2);
    }

    #[test]
    fn too_many_columns_is_a_format_error() {
        let cells = "<td>x</td>".repeat(MAX_COLUMNS + 1);
        let html = format!("<table><tr>{cells}</tr></table>");
        match decode_html_with(&html, &DecodeCfg::default()) {
            Err(DecodeError::Format(FormatError::TableLimit(_))) => {}
            other => panic!("expected table limit error, got {other:?}"),
        }
    }

    #[test]
    fn script_style_head_and_comments_are_ignored() {
        let html = "<html><head><title>Hidden title</title><style>.x { color: red }</style>\
                    <script>var a = 1 < 2; document.write('<p>no</p>');</script></head>\
                    <body><p>visible</p><!-- hidden comment --></body></html>";
        let events = decode_html(html);
        let blocks = blocks(&events);
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Text("visible".into())],
            }
        );
    }

    #[test]
    fn unknown_tags_keep_their_text() {
        let events = decode_html("<section><custom>keep <mark>this</mark></custom></section>");
        let blocks = blocks(&events);
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Text("keep this".into())],
            }
        );
    }

    #[test]
    fn blockquote_renders_quoted_blocks() {
        let events = decode_html("<blockquote><p>quoted</p><p>again</p></blockquote>");
        let blocks = blocks(&events);
        match &blocks[0].kind {
            BlockKind::Quote { blocks } => assert_eq!(blocks.len(), 2),
            other => panic!("expected quote, got {other:?}"),
        }
        assert_eq!(render_events(events), "> quoted\n>\n> again\n");
    }

    #[test]
    fn selector_matches_tag_class_and_id() {
        let html = "<div class=\"a\"><p>first</p></div><p id=\"target\">second</p><p>third</p>";
        for (selector, expected) in [
            ("p", vec!["first", "second", "third"]),
            ("p#target", vec!["second"]),
            (".a", vec!["first"]),
            ("div.a", vec!["first"]),
        ] {
            let cfg = DecodeCfg {
                html_selector: Some(selector.into()),
                ..DecodeCfg::default()
            };
            let events = decode_html_with(html, &cfg).expect("decode");
            let blocks = blocks(&events);
            let actual = blocks
                .iter()
                .map(|block| match &block.kind {
                    BlockKind::Paragraph { spans } => span_text(spans),
                    other => panic!("expected paragraph, got {other:?}"),
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "selector {selector}");
        }
    }

    #[test]
    fn unsupported_and_unmatched_selectors() {
        for selector in ["> p", "a, b", "[href]", "*", "", "p > a"] {
            let cfg = DecodeCfg {
                html_selector: Some(selector.into()),
                ..DecodeCfg::default()
            };
            assert!(
                matches!(
                    decode_html_with("<p>x</p>", &cfg),
                    Err(DecodeError::Config(_))
                ),
                "selector {selector:?} should be rejected"
            );
        }
        let cfg = DecodeCfg {
            html_selector: Some(".missing".into()),
            ..DecodeCfg::default()
        };
        assert!(decode_html_with("<p>x</p>", &cfg)
            .expect("decode")
            .is_empty());
    }

    #[test]
    fn deep_nesting_is_bounded_and_keeps_text() {
        let warnings = Arc::new(AtomicUsize::new(0));
        let subscriber = WarnCounter(Arc::clone(&warnings));
        let events = tracing::subscriber::with_default(subscriber, || {
            let cfg = DecodeCfg::default();
            let state = ParserState::new(None, cfg.table_chunk_rows, cfg.table_chunk_bytes);
            let sink = HtmlSink {
                state: std::cell::RefCell::new(state),
            };
            let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
            let queue = BufferQueue::default();

            queue.push_back(StrTendril::from_slice(&"<div>".repeat(1000)));
            let _ = tokenizer.feed(&queue);
            {
                let state = tokenizer.sink.state.borrow();
                assert_eq!(
                    state.stack.len(),
                    MAX_STACK_DEPTH,
                    "stack must not exceed the depth limit"
                );
                assert_eq!(state.warnings.depth_overflow, 1000 - MAX_STACK_DEPTH);
                assert_eq!(state.suppressed, 1000 - MAX_STACK_DEPTH);
            }

            let tail = format!("keep me{}", "</div>".repeat(1000));
            queue.push_back(StrTendril::from_slice(&tail));
            let _ = tokenizer.feed(&queue);
            {
                let state = tokenizer.sink.state.borrow();
                assert_eq!(state.stack.len(), 0, "all frames must close");
                assert_eq!(state.suppressed, 0, "dropped frames must close too");
            }
            tokenizer.end();
            let events = std::mem::take(&mut tokenizer.sink.state.borrow_mut().events)
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .expect("sync decode");
            events
        });
        assert!(
            warnings.load(Ordering::SeqCst) >= 1,
            "depth limit must WARN"
        );
        let emitted = blocks(&events);
        assert_eq!(emitted.len(), 1, "unexpected blocks: {emitted:?}");
        assert_eq!(
            emitted[0].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Text("keep me".into())],
            }
        );
    }

    #[test]
    fn raw_element_dropped_by_depth_limit_does_not_leak_content() {
        let html = format!(
            "{}<script>hidden</script>keep me{}",
            "<div>".repeat(1000),
            "</div>".repeat(1000)
        );
        let events = decode_html(&html);
        let emitted = blocks(&events);
        assert_eq!(emitted.len(), 1, "unexpected blocks: {emitted:?}");
        assert_eq!(
            emitted[0].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Text("keep me".into())],
            }
        );
    }

    #[test]
    fn selector_on_void_elements_ends_the_selection() {
        for (selector, html, expected) in [
            (
                "img",
                "<p>before</p><img src=\"a.png\" alt=\"pic\"><p>after</p>",
                BlockKind::Image {
                    src: "a.png".into(),
                    alt: "pic".into(),
                },
            ),
            ("hr", "<p>before</p><hr><p>after</p>", BlockKind::Rule),
            (
                ".pic",
                "<img class=\"pic\" src=\"b.png\"><p>after</p>",
                BlockKind::Image {
                    src: "b.png".into(),
                    alt: String::new(),
                },
            ),
            ("#sep", "<hr id=\"sep\"><p>after</p>", BlockKind::Rule),
        ] {
            let cfg = DecodeCfg {
                html_selector: Some(selector.into()),
                ..DecodeCfg::default()
            };
            let events = decode_html_with(html, &cfg).expect("decode");
            let emitted = blocks(&events);
            assert_eq!(emitted.len(), 1, "selector {selector}: {emitted:?}");
            assert_eq!(emitted[0].kind, expected, "selector {selector}");
            assert_eq!(emitted[0].source, SourceKind::Native);
        }
    }

    #[test]
    fn void_element_inside_an_active_selection_keeps_it_open() {
        let cfg = DecodeCfg {
            html_selector: Some(".wrap".into()),
            ..DecodeCfg::default()
        };
        let html = "<div class=\"wrap\"><p>one</p><img src=\"i.png\"><p>two</p></div>";
        let events = decode_html_with(html, &cfg).expect("decode");
        let emitted = blocks(&events);
        assert_eq!(emitted.len(), 3, "unexpected blocks: {emitted:?}");
        assert_eq!(
            emitted[0].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Text("one".into())],
            }
        );
        assert_eq!(
            emitted[1].kind,
            BlockKind::Image {
                src: "i.png".into(),
                alt: String::new(),
            }
        );
        assert_eq!(
            emitted[2].kind,
            BlockKind::Paragraph {
                spans: vec![Span::Text("two".into())],
            }
        );
    }

    #[test]
    fn malformed_html_does_not_panic_and_closes_on_eof() {
        for html in [
            "<p>unclosed",
            "<div><p>x</div><b>y",
            "<<<",
            "<table><tr><td>x",
            "<ul><li>a<li>b",
            "<p>a</span></p>",
            "<script>unterminated",
        ] {
            let _ = decode_html(html);
        }
        assert_eq!(rendered("<p>unclosed"), "unclosed\n");
    }

    #[test]
    fn decodes_bom_utf8_utf16_and_windows_1251() {
        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend_from_slice(b"<p>");
        utf8.extend_from_slice("Привет, мир!".as_bytes());
        utf8.extend_from_slice(b"</p>");
        let events = decode_bytes(utf8, &DecodeCfg::default()).expect("decode");
        assert_eq!(span_text(&paragraph_spans(&events)), "Привет, мир!");

        for (bom, little_endian) in [([0xFF, 0xFE], true), ([0xFE, 0xFF], false)] {
            let mut bytes = bom.to_vec();
            for unit in "<p>Привет мир!</p>".encode_utf16() {
                if little_endian {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                } else {
                    bytes.extend_from_slice(&unit.to_be_bytes());
                }
            }
            let events = decode_bytes(bytes, &DecodeCfg::default()).expect("decode");
            assert_eq!(span_text(&paragraph_spans(&events)), "Привет мир!");
        }

        let cyrillic = "Это пример русского текста в кодировке Windows-1251. \
                        Он содержит достаточно букв и слов, чтобы определить кодировку \
                        статистическим методом. Привет мир, как дела?"
            .repeat(4);
        let source = format!("<p>{cyrillic}</p>");
        let (bytes, _, _) = encoding_rs::WINDOWS_1251.encode(&source);
        let events = decode_bytes(bytes.into_owned(), &DecodeCfg::default()).expect("decode");
        assert_eq!(span_text(&paragraph_spans(&events)), cyrillic);
    }

    #[test]
    fn invalid_bytes_are_replaced_without_losing_text() {
        let cfg = DecodeCfg {
            encoding: EncodingChoice::Utf8,
            ..DecodeCfg::default()
        };
        let mut bytes = b"<p>\xFFx</p>".to_vec();
        bytes[3] = 0xFF;
        let events = decode_bytes(bytes, &cfg).expect("decode");
        assert_eq!(span_text(&paragraph_spans(&events)), "\u{FFFD}x");
    }

    fn paragraph_spans(events: &[IrEvent]) -> Vec<Span> {
        match &blocks(events)[0].kind {
            BlockKind::Paragraph { spans } => spans.clone(),
            other => panic!("expected paragraph, got {other:?}"),
        }
    }

    struct TwoStepRead {
        first: Vec<u8>,
        rest: Vec<u8>,
        second_read: Arc<AtomicBool>,
    }

    impl Read for TwoStepRead {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let source = if self.first.is_empty() {
                self.second_read.store(true, Ordering::SeqCst);
                &mut self.rest
            } else {
                &mut self.first
            };
            let count = source.len().min(buf.len());
            buf[..count].copy_from_slice(&source[..count]);
            source.drain(..count);
            Ok(count)
        }
    }

    #[test]
    fn first_block_arrives_before_the_second_read() {
        let second_read = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&second_read);
        let mut first = b"<h1>early</h1>".to_vec();
        while first.len() < ENCODING_SAMPLE_MAX_BYTES + 64 {
            first.extend_from_slice(b"filler ");
        }
        let source = ByteSource::from_reader(
            Box::new(TwoStepRead {
                first,
                rest: b"<p>late</p>".to_vec(),
                second_read: flag,
            }),
            4096,
        );
        let mut stream = HtmlDecoder::new()
            .decode(source, &DecodeCfg::default())
            .expect("decode");
        let event = stream.next().expect("first event").expect("valid event");
        assert!(!second_read.load(Ordering::SeqCst));
        match event {
            IrEvent::Block(block) => assert_eq!(
                block.kind,
                BlockKind::Heading {
                    level: 1,
                    spans: vec![Span::Text("early".into())],
                }
            ),
            other => panic!("expected a block, got {other:?}"),
        }
    }

    #[test]
    fn file_source_decodes_and_empty_file_is_empty() {
        let mut file = NamedTempFile::new().expect("temp file");
        file.write_all(b"<p>from file</p>").expect("write");
        file.flush().expect("flush");
        let source = ByteSource::from_path(file.path(), 0).expect("from_path");
        let events = HtmlDecoder::new()
            .decode(source, &DecodeCfg::default())
            .expect("decode")
            .collect::<Result<Vec<_>, _>>()
            .expect("events");
        assert_eq!(span_text(&paragraph_spans(&events)), "from file");

        let empty = NamedTempFile::new().expect("temp file");
        let source = ByteSource::from_path(empty.path(), 0).expect("from_path");
        let count = HtmlDecoder::new()
            .decode(source, &DecodeCfg::default())
            .expect("decode")
            .count();
        assert_eq!(count, 0);
    }

    #[test]
    #[ignore = "synthetic 12 MiB memory/backpressure check"]
    fn large_document_keeps_memory_bounded() {
        let html = format!("<p>{}</p>", "word ".repeat(2_400_000));
        assert!(html.len() > 10 * 1024 * 1024);
        let cfg = DecodeCfg {
            table_chunk_rows: 64,
            table_chunk_bytes: 4096,
            ..DecodeCfg::default()
        };
        let events = decode_html_with(&html, &cfg).expect("decode");
        let blocks = blocks(&events);
        assert!(blocks.len() >= 10, "expected bounded paragraph splits");
        let mut total = 0usize;
        for block in &blocks {
            match &block.kind {
                BlockKind::Paragraph { spans } => {
                    let size = spans_bytes(spans);
                    assert!(size <= PARAGRAPH_MAX_BYTES);
                    total += size;
                }
                other => panic!("unexpected block: {other:?}"),
            }
        }
        assert!(total >= 12_000_000 - 8, "lost characters: {total}");
        assert!(total <= 12_000_000, "unexpected extra characters: {total}");
    }

    proptest! {
        #[test]
        fn text_href_and_alt_characters_are_preserved(
            chars in prop::collection::vec(
                prop_oneof![
                    Just('a'), Just('b'), Just('ю'), Just('я'), Just('*'), Just('|'),
                    Just('#'), Just('<'), Just('>'), Just('\\'), Just('&'), Just('_'),
                    Just('🎉'), Just('😀'),
                ],
                1..30
            )
        ) {
            let text: String = chars.iter().collect();
            let escaped = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            let html = format!(
                "<p>{escaped}</p><a href=\"/{escaped}\">link</a><img src=\"x\" alt=\"{escaped}\">"
            );
            let output = rendered(&html);
            let compact: String = output.chars().filter(|ch| !ch.is_whitespace()).collect();
            let expected: String = chars.iter().filter(|ch| !ch.is_ascii_whitespace()).collect();
            prop_assert!(is_subsequence(&expected, &compact), "output: {output:?}");
        }
    }
}
