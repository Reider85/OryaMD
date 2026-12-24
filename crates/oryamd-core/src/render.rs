//! Streaming GFM Markdown renderer.
//!
//! [`render`] consumes an [`IrStream`] event by event and writes GFM Markdown
//! to the destination immediately: it never collects the document and never
//! flushes a writer it does not own. Blocks are separated by exactly one blank
//! line, a non-empty document ends with exactly one `\n` and an empty document
//! produces empty output. Chunks of one streamed table are glued into a single
//! table without repeated headers or blank lines between chunks; the chunk
//! protocol is validated with [`TableChunkValidator`] and violations are
//! reported as [`RenderError::Protocol`].
//!
//! Escaping inserts backslashes and never removes source characters: `\\`,
//! `*`, `_`, `|`, `<` and `>` are escaped in text everywhere, while `#` is
//! escaped only at the start of a line or cell where it would open an ATX
//! heading. Inside table cells a `|` in inline code or a link target is
//! escaped too. All `\r\n` and `\r` line endings are normalized to `\n` in the
//! output; inside table cells line breaks in spans and link targets become
//! `<br>` so that each GFM row stays on a single physical line.

use std::io::Write;

use crate::error::{DecodeError, RenderError};
use crate::ir::{
    Align, AnnotationValue, Annotations, Block, BlockKind, IrEvent, ListItem, Span,
    TableChunkValidator, ANNOTATION_HAS_HEADER,
};
use crate::IrStream;

/// Counters produced by a successful [`render`] run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderStats {
    /// Number of [`IrEvent::Block`] events consumed.
    pub blocks: u64,
    /// Number of tables: complete [`BlockKind::Table`] blocks plus streamed
    /// tables counted at their first [`crate::ir::TableChunk`].
    pub tables: u64,
    /// Number of table data rows written across all tables.
    pub table_rows: u64,
    /// Number of bytes written to the destination, including separators.
    pub bytes_written: u64,
}

/// Incremental GFM renderer that consumes one [`IrEvent`] at a time.
///
/// [`Renderer`] keeps only the state needed for the current event: the chunk
/// protocol validator, separator flags and two reusable string buffers. It is
/// the building block used by [`render`] and by the streaming pipeline; it never
/// flushes a writer it does not own.
pub struct Renderer<W: Write> {
    out: W,
    stats: RenderStats,
    validator: TableChunkValidator,
    pending_separator: bool,
    open_table_width: usize,
    event_buf: String,
    line_buf: String,
}

impl<W: Write> Renderer<W> {
    /// Creates a renderer writing Markdown to `out`.
    pub fn new(out: W) -> Self {
        Self {
            out,
            stats: RenderStats::default(),
            validator: TableChunkValidator::new(),
            pending_separator: false,
            open_table_width: 0,
            event_buf: String::new(),
            line_buf: String::new(),
        }
    }

    /// Returns the counters accumulated so far.
    pub fn stats(&self) -> &RenderStats {
        &self.stats
    }

    /// Renders a single event, writing its bytes to the destination immediately.
    ///
    /// Chunk protocol violations are reported as [`RenderError::Protocol`].
    pub fn render_event(&mut self, event: IrEvent) -> Result<(), RenderError> {
        self.validator.validate(&event).map_err(map_decode_error)?;

        let continuation = matches!(&event, IrEvent::TableChunk(chunk) if !chunk.is_first);
        self.event_buf.clear();
        match &event {
            IrEvent::Block(block) => {
                self.stats.blocks += 1;
                if let BlockKind::Table { rows, .. } = &block.kind {
                    self.stats.tables += 1;
                    self.stats.table_rows += rows.len() as u64;
                }
                render_block(block, &mut self.event_buf);
            }
            IrEvent::TableChunk(chunk) => {
                if chunk.is_first {
                    self.stats.tables += 1;
                    self.open_table_width = table_width(&chunk.header, &chunk.align, &chunk.rows);
                    let header_present =
                        header_is_recognized(&chunk.annotations) && !chunk.header.is_empty();
                    render_table_head(
                        &chunk.header,
                        &chunk.align,
                        self.open_table_width,
                        header_present,
                        &mut self.event_buf,
                    );
                    if !header_present && !chunk.header.is_empty() {
                        render_row(&chunk.header, self.open_table_width, &mut self.event_buf);
                    }
                }
                for row in &chunk.rows {
                    render_row(row, self.open_table_width, &mut self.event_buf);
                }
                self.stats.table_rows += chunk.rows.len() as u64;
            }
        }

        if self.event_buf.is_empty() {
            return Ok(());
        }
        self.line_buf.clear();
        if self.pending_separator && !continuation {
            self.line_buf.push('\n');
        }
        push_normalized_lf(&self.event_buf, &mut self.line_buf);
        write_all(&mut self.out, &mut self.stats, &self.line_buf)?;
        self.pending_separator = !matches!(&event, IrEvent::TableChunk(chunk) if !chunk.is_last);
        Ok(())
    }

    /// Finishes rendering, validating that no table was left open.
    pub fn finish(self) -> Result<RenderStats, RenderError> {
        self.validator.finish().map_err(map_decode_error)?;
        Ok(self.stats)
    }

    /// Consumes a whole stream lazily and returns the final counters.
    ///
    /// The bytes of each event reach the writer before the next event is pulled
    /// from `input`. A table whose header is absent (empty `header` or
    /// `has_header = false`) is emitted with a row of empty header cells followed
    /// by the delimiter row; if such a table still carries header spans, they
    /// are written as its first data row so that no source characters are lost.
    pub fn render_stream(mut self, input: IrStream) -> Result<RenderStats, RenderError> {
        for event in input {
            let event = event.map_err(map_decode_error)?;
            self.render_event(event)?;
        }
        self.finish()
    }
}

/// Renders an IR event stream as GFM Markdown.
///
/// Events are consumed lazily: the bytes of an event reach `out` before the
/// next event is pulled from `input`. Only reusable buffers sized for one
/// event are kept. An entirely empty table produces no output.
pub fn render(input: IrStream, out: &mut dyn Write) -> Result<RenderStats, RenderError> {
    Renderer::new(out).render_stream(input)
}

fn map_decode_error(error: DecodeError) -> RenderError {
    match error {
        DecodeError::Io(io) => RenderError::Io(io),
        DecodeError::Protocol(message) => RenderError::Protocol(message),
        other => RenderError::Decode(other),
    }
}

fn write_all<W: Write>(
    out: &mut W,
    stats: &mut RenderStats,
    bytes: &str,
) -> Result<(), RenderError> {
    out.write_all(bytes.as_bytes())?;
    stats.bytes_written += bytes.len() as u64;
    Ok(())
}

fn render_block(block: &Block, buf: &mut String) {
    match &block.kind {
        BlockKind::Heading { level, spans } => {
            let level = (*level).clamp(1, 6);
            for _ in 0..level {
                buf.push('#');
            }
            buf.push(' ');
            render_spans(spans, buf, false, false);
        }
        BlockKind::Paragraph { spans } => {
            render_spans(spans, buf, true, false);
        }
        BlockKind::Table {
            header,
            rows,
            align,
        } => {
            let width = table_width(header, align, rows);
            if width > 0 {
                let header_present = header_is_recognized(&block.annotations) && !header.is_empty();
                render_table_head(header, align, width, header_present, buf);
                if !header_present && !header.is_empty() {
                    render_row(header, width, buf);
                }
                for row in rows {
                    render_row(row, width, buf);
                }
            }
            return;
        }
        BlockKind::List {
            ordered,
            start,
            items,
        } => {
            let mut number = *start;
            for item in items {
                render_list_item(item, *ordered, number, buf);
                if *ordered {
                    number = number.saturating_add(1);
                }
            }
            return;
        }
        BlockKind::CodeBlock { lang, text } => {
            let fence_len = max_backtick_run(text).saturating_add(1).max(3);
            let fence = "`".repeat(fence_len);
            buf.push_str(&fence);
            if let Some(lang) = lang {
                buf.push_str(lang);
            }
            buf.push('\n');
            push_normalized_lf(text, buf);
            if !buf.ends_with('\n') {
                buf.push('\n');
            }
            buf.push_str(&fence);
        }
        BlockKind::Quote { blocks } => {
            let mut inner = String::new();
            render_separated_blocks(blocks, &mut inner);
            let body = inner.strip_suffix('\n').unwrap_or(&inner);
            if body.is_empty() {
                buf.push('>');
            } else {
                for line in body.split('\n') {
                    if line.is_empty() {
                        buf.push('>');
                    } else {
                        buf.push_str("> ");
                        buf.push_str(line);
                    }
                    buf.push('\n');
                }
                if buf.ends_with('\n') {
                    buf.pop();
                }
            }
        }
        BlockKind::Rule => buf.push_str("---"),
        BlockKind::Image { src, alt } => {
            buf.push_str("![");
            push_normalized_lf(alt, buf);
            buf.push_str("](");
            push_normalized_lf(src, buf);
            buf.push(')');
        }
        BlockKind::Unknown { raw, hint: _ } => {
            if !raw.is_empty() {
                push_normalized_lf(raw, buf);
                if !buf.ends_with('\n') {
                    buf.push('\n');
                }
                return;
            }
            return;
        }
    }
    buf.push('\n');
}

fn render_separated_blocks(blocks: &[Block], buf: &mut String) {
    for (index, block) in blocks.iter().enumerate() {
        if index > 0 {
            buf.push('\n');
        }
        render_block(block, buf);
    }
}

fn render_list_item(item: &ListItem, ordered: bool, number: u32, buf: &mut String) {
    let indent = "  ".repeat(usize::from(item.depth));
    buf.push_str(&indent);
    match item.task {
        Some(true) => buf.push_str("- [x] "),
        Some(false) => buf.push_str("- [ ] "),
        None if ordered => {
            buf.push_str(&number.to_string());
            buf.push_str(". ");
        }
        None => buf.push_str("- "),
    }

    let mut blocks = item.blocks.iter();
    let inlined = match item.blocks.first() {
        Some(Block {
            kind: BlockKind::Paragraph { spans },
            ..
        }) => {
            render_spans(spans, buf, false, false);
            true
        }
        _ => false,
    };
    buf.push('\n');
    if inlined {
        blocks.next();
    }

    let content_indent = "  ".repeat(usize::from(item.depth) + 1);
    for block in blocks {
        if matches!(block.kind, BlockKind::List { .. }) {
            render_block(block, buf);
            continue;
        }
        let mut nested = String::new();
        render_block(block, &mut nested);
        push_indented(&nested, &content_indent, buf);
    }
}

fn push_indented(text: &str, indent: &str, buf: &mut String) {
    let body = text.strip_suffix('\n').unwrap_or(text);
    for line in body.split('\n') {
        if line.is_empty() {
            buf.push('\n');
        } else {
            buf.reserve(indent.len() + line.len() + 1);
            buf.push_str(indent);
            buf.push_str(line);
            buf.push('\n');
        }
    }
}

fn render_spans(spans: &[Span], buf: &mut String, at_line_start: bool, in_cell: bool) -> bool {
    let mut at_line_start = at_line_start;
    for span in spans {
        at_line_start = render_span(span, buf, at_line_start, in_cell);
    }
    at_line_start
}

fn render_span(span: &Span, buf: &mut String, at_line_start: bool, in_cell: bool) -> bool {
    match span {
        Span::Text(text) => render_text_span(text, buf, at_line_start, in_cell),
        Span::Code(code) => {
            render_code_span(code, in_cell, buf);
            !in_cell && matches!(code.chars().last(), Some('\n' | '\r'))
        }
        Span::Bold(inner) => {
            buf.push_str("**");
            let end = render_spans(inner, buf, at_line_start, in_cell);
            buf.push_str("**");
            end
        }
        Span::Italic(inner) => {
            buf.push('*');
            let end = render_spans(inner, buf, at_line_start, in_cell);
            buf.push('*');
            end
        }
        Span::Link { href, spans } => {
            buf.push('[');
            let end = render_spans(spans, buf, at_line_start, in_cell);
            buf.push_str("](");
            if in_cell {
                push_cell_content(href, buf, true);
            } else {
                push_normalized_lf(href, buf);
            }
            buf.push(')');
            end
        }
    }
}

fn render_text_span(text: &str, buf: &mut String, at_line_start: bool, in_cell: bool) -> bool {
    let mut line_start = at_line_start;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, '\r' | '\n') {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if in_cell {
                buf.push_str("<br>");
                line_start = false;
            } else {
                buf.push('\n');
                line_start = true;
            }
            continue;
        }
        let escape = match ch {
            '\\' | '*' | '_' | '|' | '<' | '>' => true,
            '#' => line_start,
            _ => false,
        };
        if escape {
            buf.push('\\');
        }
        buf.push(ch);
        line_start = false;
    }
    !in_cell && line_start
}

fn render_code_span(code: &str, in_cell: bool, buf: &mut String) {
    let run = max_backtick_run(code);
    if run == 0 {
        buf.push('`');
        push_code_content(code, in_cell, buf);
        buf.push('`');
    } else {
        let fence = "`".repeat(run + 1);
        buf.push_str(&fence);
        buf.push(' ');
        push_code_content(code, in_cell, buf);
        buf.push(' ');
        buf.push_str(&fence);
    }
}

fn push_code_content(code: &str, in_cell: bool, buf: &mut String) {
    if in_cell {
        push_cell_content(code, buf, true);
    } else {
        push_normalized_lf(code, buf);
    }
}

/// Writes cell content without physical line breaks: newlines become `<br>`
/// and `|` is escaped when `escape_pipe` is set.
fn push_cell_content(text: &str, buf: &mut String, escape_pipe: bool) {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' | '\n' => {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                buf.push_str("<br>");
            }
            '|' if escape_pipe => buf.push_str("\\|"),
            other => buf.push(other),
        }
    }
}

fn max_backtick_run(text: &str) -> usize {
    let mut max = 0usize;
    let mut current = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            max = max.max(current);
        } else {
            current = 0;
        }
    }
    max
}

fn push_normalized_lf(text: &str, buf: &mut String) {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                buf.push('\n');
            }
            other => buf.push(other),
        }
    }
}

fn table_width(header: &[Span], align: &[Align], rows: &[Vec<Span>]) -> usize {
    let width = header.len().max(align.len());
    rows.iter().fold(width, |acc, row| acc.max(row.len()))
}

fn header_is_recognized(annotations: &Annotations) -> bool {
    !matches!(
        annotations.get(ANNOTATION_HAS_HEADER),
        Some(AnnotationValue::Bool(false))
    )
}

fn render_table_head(
    header: &[Span],
    align: &[Align],
    width: usize,
    header_present: bool,
    buf: &mut String,
) {
    if width == 0 {
        return;
    }
    if header_present {
        render_row(header, width, buf);
    } else {
        render_row(&[], width, buf);
    }
    render_delimiter(align, width, buf);
}

fn render_row(cells: &[Span], width: usize, buf: &mut String) {
    buf.push('|');
    for index in 0..width {
        buf.push(' ');
        if let Some(cell) = cells.get(index) {
            render_span(cell, buf, true, true);
        }
        buf.push(' ');
        buf.push('|');
    }
    buf.push('\n');
}

fn render_delimiter(align: &[Align], width: usize, buf: &mut String) {
    buf.push('|');
    for index in 0..width {
        let cell = match align.get(index) {
            Some(Align::Left) => " :--- ",
            Some(Align::Center) => " :---: ",
            Some(Align::Right) => " ---: ",
            _ => " --- ",
        };
        buf.push_str(cell);
        buf.push('|');
    }
    buf.push('\n');
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use proptest::prelude::*;

    use super::*;
    use crate::error::IoError;
    use crate::ir::{Annotations, SourceKind, TableChunk};

    fn ok_event(event: IrEvent) -> Result<IrEvent, DecodeError> {
        Ok(event)
    }

    fn block(kind: BlockKind) -> Block {
        Block::new(kind, SourceKind::Raw)
    }

    fn para(text: &str) -> Block {
        block(BlockKind::Paragraph {
            spans: vec![Span::Text(text.into())],
        })
    }

    fn text_spans(values: &[&str]) -> Vec<Span> {
        values.iter().map(|v| Span::Text((*v).into())).collect()
    }

    fn rows(values: &[&[&str]]) -> Vec<Vec<Span>> {
        values.iter().map(|row| text_spans(row)).collect()
    }

    fn chunk(
        table_id: u64,
        first: bool,
        last: bool,
        header: &[&str],
        table_rows: &[&[&str]],
    ) -> IrEvent {
        IrEvent::TableChunk(TableChunk {
            table_id,
            source: SourceKind::Native,
            header: text_spans(header),
            rows: rows(table_rows),
            align: vec![Align::None; header.len()],
            is_first: first,
            is_last: last,
            annotations: Annotations::new(),
        })
    }

    fn render_events(events: Vec<IrEvent>) -> (String, RenderStats) {
        let mut output = Vec::new();
        let stats = render(Box::new(events.into_iter().map(ok_event)), &mut output)
            .expect("rendering test events must succeed");
        (
            String::from_utf8(output).expect("markdown must be utf8"),
            stats,
        )
    }

    #[test]
    fn golden_renders_every_block_kind_and_span() {
        let all_spans = vec![
            Span::Text("a".into()),
            Span::Bold(vec![Span::Text("b".into())]),
            Span::Italic(vec![Span::Text("c".into())]),
            Span::Code("d".into()),
            Span::Link {
                href: "u".into(),
                spans: vec![Span::Text("e".into())],
            },
        ];
        let nested = BlockKind::List {
            ordered: false,
            start: 1,
            items: vec![
                ListItem {
                    depth: 0,
                    task: None,
                    blocks: vec![para("a")],
                },
                ListItem {
                    depth: 1,
                    task: None,
                    blocks: vec![para("b")],
                },
            ],
        };
        let item_with_nested_list = BlockKind::List {
            ordered: false,
            start: 1,
            items: vec![ListItem {
                depth: 0,
                task: None,
                blocks: vec![
                    para("foo"),
                    block(BlockKind::List {
                        ordered: false,
                        start: 1,
                        items: vec![ListItem {
                            depth: 1,
                            task: None,
                            blocks: vec![para("bar")],
                        }],
                    }),
                ],
            }],
        };
        let task_list = BlockKind::List {
            ordered: false,
            start: 1,
            items: vec![
                ListItem {
                    depth: 0,
                    task: Some(false),
                    blocks: vec![para("todo")],
                },
                ListItem {
                    depth: 0,
                    task: Some(true),
                    blocks: vec![para("done")],
                },
            ],
        };
        let ordered_list = BlockKind::List {
            ordered: true,
            start: 3,
            items: vec![para("x"), para("y")]
                .into_iter()
                .map(|block_| ListItem {
                    depth: 0,
                    task: None,
                    blocks: vec![block_],
                })
                .collect(),
        };
        let table = BlockKind::Table {
            header: text_spans(&["A", "B", "C", "D"]),
            rows: rows(&[&["1", "2", "3", "4"]]),
            align: vec![Align::None, Align::Left, Align::Center, Align::Right],
        };
        let headerless_table = BlockKind::Table {
            header: Vec::new(),
            rows: rows(&[&["a", "b"]]),
            align: vec![Align::None, Align::None],
        };
        let mut unrecognized_header = Block::new(
            BlockKind::Table {
                header: text_spans(&["x", "y"]),
                rows: rows(&[&["1", "2"]]),
                align: vec![Align::None, Align::None],
            },
            SourceKind::Detected,
        );
        unrecognized_header
            .annotations
            .insert(ANNOTATION_HAS_HEADER.into(), AnnotationValue::Bool(false));

        let cases: Vec<(Block, &str)> = vec![
            (
                block(BlockKind::Heading {
                    level: 1,
                    spans: text_spans(&["Title"]),
                }),
                "# Title\n",
            ),
            (
                block(BlockKind::Heading {
                    level: 0,
                    spans: text_spans(&["Title"]),
                }),
                "# Title\n",
            ),
            (
                block(BlockKind::Heading {
                    level: 9,
                    spans: text_spans(&["Title"]),
                }),
                "###### Title\n",
            ),
            (
                block(BlockKind::Paragraph { spans: all_spans }),
                "a**b***c*`d`[e](u)\n",
            ),
            (para("hello"), "hello\n"),
            (block(BlockKind::Rule), "---\n"),
            (
                block(BlockKind::Image {
                    src: "a.png".into(),
                    alt: "pic".into(),
                }),
                "![pic](a.png)\n",
            ),
            (
                block(BlockKind::Unknown {
                    raw: "%% raw %%".into(),
                    hint: Some("h".into()),
                }),
                "%% raw %%\n",
            ),
            (
                block(BlockKind::Unknown {
                    raw: "line\n".into(),
                    hint: None,
                }),
                "line\n",
            ),
            (
                block(BlockKind::Unknown {
                    raw: String::new(),
                    hint: None,
                }),
                "",
            ),
            (
                block(BlockKind::CodeBlock {
                    lang: Some("rust".into()),
                    text: "fn main() {}".into(),
                }),
                "```rust\nfn main() {}\n```\n",
            ),
            (
                block(BlockKind::CodeBlock {
                    lang: None,
                    text: "```\ninner\n".into(),
                }),
                "````\n```\ninner\n````\n",
            ),
            (
                block(BlockKind::Quote {
                    blocks: vec![para("q"), block(BlockKind::Rule)],
                }),
                "> q\n>\n> ---\n",
            ),
            (block(BlockKind::Quote { blocks: Vec::new() }), ">\n"),
            (block(nested), "- a\n  - b\n"),
            (block(item_with_nested_list), "- foo\n  - bar\n"),
            (block(task_list), "- [ ] todo\n- [x] done\n"),
            (block(ordered_list), "3. x\n4. y\n"),
            (
                block(table),
                "| A | B | C | D |\n| --- | :--- | :---: | ---: |\n| 1 | 2 | 3 | 4 |\n",
            ),
            (
                block(headerless_table),
                "|  |  |\n| --- | --- |\n| a | b |\n",
            ),
            (
                unrecognized_header,
                "|  |  |\n| --- | --- |\n| x | y |\n| 1 | 2 |\n",
            ),
            (
                block(BlockKind::Table {
                    header: Vec::new(),
                    rows: Vec::new(),
                    align: Vec::new(),
                }),
                "",
            ),
            (
                block(BlockKind::Paragraph {
                    spans: vec![Span::Text("\\ * _ | # < > C#".into())],
                }),
                "\\\\ \\* \\_ \\| # \\< \\> C#\n",
            ),
            (
                block(BlockKind::Paragraph {
                    spans: vec![Span::Text("# heading".into())],
                }),
                "\\# heading\n",
            ),
            (
                block(BlockKind::Paragraph {
                    spans: vec![Span::Text("a\n# b".into())],
                }),
                "a\n\\# b\n",
            ),
            (
                block(BlockKind::Table {
                    header: text_spans(&["a|b"]),
                    rows: rows(&[&["c"]]),
                    align: vec![Align::None],
                }),
                "| a\\|b |\n| --- |\n| c |\n",
            ),
            (
                block(BlockKind::Table {
                    header: text_spans(&["x"]),
                    rows: rows(&[&["`a|b`"]]),
                    align: vec![Align::None],
                }),
                "| x |\n| --- |\n| `a\\|b` |\n",
            ),
        ];

        for (input, expected) in cases {
            let (output, _) = render_events(vec![IrEvent::Block(input.clone())]);
            assert_eq!(output, expected, "wrong output for block {input:?}");
        }
    }

    #[test]
    fn blocks_are_separated_by_one_blank_line_and_end_with_one_newline() {
        let (output, _) = render_events(vec![
            IrEvent::Block(para("one")),
            IrEvent::Block(para("two")),
            IrEvent::Block(block(BlockKind::Rule)),
        ]);
        assert_eq!(output, "one\n\ntwo\n\n---\n");

        let (output, _) = render_events(vec![
            IrEvent::Block(block(BlockKind::Unknown {
                raw: String::new(),
                hint: None,
            })),
            IrEvent::Block(para("real")),
        ]);
        assert_eq!(output, "real\n");
    }

    #[test]
    fn three_chunks_render_identically_to_a_complete_table() {
        let complete = IrEvent::Block(block(BlockKind::Table {
            header: text_spans(&["h1", "h2"]),
            rows: rows(&[&["1", "2"], &["3", "4"], &["5", "6"]]),
            align: vec![Align::None, Align::None],
        }));
        let chunks = vec![
            chunk(0, true, false, &["h1", "h2"], &[&["1", "2"]]),
            chunk(0, false, false, &["h1", "h2"], &[&["3", "4"]]),
            chunk(0, false, true, &["h1", "h2"], &[&["5", "6"]]),
        ];

        let (whole, whole_stats) = render_events(vec![complete]);
        let (streamed, streamed_stats) = render_events(chunks);
        assert_eq!(streamed, whole);
        assert_eq!(streamed_stats.tables, whole_stats.tables);
        assert_eq!(streamed_stats.table_rows, whole_stats.table_rows);
        assert_eq!(streamed_stats.bytes_written, whole_stats.bytes_written);
        assert_eq!(whole_stats.blocks, 1);
        assert_eq!(streamed_stats.blocks, 0);
    }

    #[test]
    fn multiple_chunked_tables_are_separated_by_one_blank_line() {
        let events = vec![
            chunk(0, true, true, &["h1"], &[&["a"]]),
            IrEvent::Block(block(BlockKind::Rule)),
            chunk(1, true, true, &["h2"], &[&["b"]]),
        ];
        let (output, stats) = render_events(events);
        assert_eq!(
            output,
            "| h1 |\n| --- |\n| a |\n\n---\n\n| h2 |\n| --- |\n| b |\n"
        );
        assert_eq!(stats.tables, 2);
        assert_eq!(stats.table_rows, 2);
    }

    #[test]
    fn chunk_protocol_violations_become_render_errors() {
        let invalid_sequences: Vec<Vec<IrEvent>> = vec![
            vec![chunk(0, false, true, &["a"], &[&["1"]])],
            vec![
                chunk(0, true, false, &["a"], &[&["1"]]),
                chunk(0, true, true, &["a"], &[&["2"]]),
            ],
            vec![
                chunk(0, true, false, &["a"], &[&["1"]]),
                chunk(0, false, true, &["b"], &[&["2"]]),
            ],
            vec![
                chunk(0, true, false, &["a"], &[&["1"]]),
                IrEvent::Block(block(BlockKind::Rule)),
                chunk(0, false, true, &["a"], &[&["2"]]),
            ],
            vec![chunk(0, true, false, &["a"], &[&["1"]])],
            vec![
                chunk(0, true, true, &["a"], &[&["1"]]),
                chunk(0, false, true, &["a"], &[&["2"]]),
            ],
        ];
        for events in invalid_sequences {
            let mut output = Vec::new();
            let result = render(Box::new(events.into_iter().map(ok_event)), &mut output);
            assert!(matches!(result, Err(RenderError::Protocol(_))));
        }
    }

    #[test]
    fn stream_errors_keep_io_and_protocol_distinctions() {
        let io_error = DecodeError::Io(IoError::config("read failed"));
        let mut output = Vec::new();
        let result = render(Box::new(vec![Err(io_error)].into_iter()), &mut output);
        assert!(matches!(result, Err(RenderError::Io(_))));

        let protocol_error = DecodeError::Protocol("broken".into());
        let mut output = Vec::new();
        let result = render(Box::new(vec![Err(protocol_error)].into_iter()), &mut output);
        assert!(matches!(result, Err(RenderError::Protocol(_))));
    }

    #[test]
    fn stream_decode_errors_preserve_their_source() {
        use std::error::Error;

        let format_error = DecodeError::Format(crate::FormatError::Invalid("bad".into()));
        let mut output = Vec::new();
        let result = render(Box::new(vec![Err(format_error)].into_iter()), &mut output);
        let error = match result {
            Err(RenderError::Decode(error)) => error,
            other => panic!("expected a preserved decode error, got {other:?}"),
        };
        assert_eq!(error.code(), "decode_format");
        assert!(error.source().is_some());
    }

    #[test]
    fn write_errors_become_render_io_errors() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut writer = FailingWriter;
        let events = vec![IrEvent::Block(block(BlockKind::Rule))];
        let result = render(Box::new(events.into_iter().map(ok_event)), &mut writer);
        assert!(matches!(result, Err(RenderError::Io(_))));
    }

    #[test]
    fn empty_and_sparse_documents() {
        let (output, stats) = render_events(Vec::new());
        assert_eq!(output, "");
        assert_eq!(stats, RenderStats::default());

        let (output, _) = render_events(vec![IrEvent::Block(block(BlockKind::Rule))]);
        assert_eq!(output, "---\n");

        let (output, _) = render_events(vec![IrEvent::Block(block(BlockKind::Unknown {
            raw: "???".into(),
            hint: Some("hint must not leak".into()),
        }))]);
        assert_eq!(output, "???\n");
    }

    #[test]
    fn crlf_and_cr_are_normalized_in_every_block_kind() {
        let cases: Vec<(IrEvent, &str)> = vec![
            (
                IrEvent::Block(block(BlockKind::Heading {
                    level: 1,
                    spans: text_spans(&["A\r\n# B\rC"]),
                })),
                "# A\n\\# B\nC\n",
            ),
            (
                IrEvent::Block(block(BlockKind::Paragraph {
                    spans: vec![Span::Code("a\r\nb\rc".into())],
                })),
                "`a\nb\nc`\n",
            ),
            (
                IrEvent::Block(block(BlockKind::List {
                    ordered: false,
                    start: 1,
                    items: vec![ListItem {
                        depth: 0,
                        task: None,
                        blocks: vec![para("a\r\nb\rc")],
                    }],
                })),
                "- a\nb\nc\n",
            ),
            (
                IrEvent::Block(block(BlockKind::CodeBlock {
                    lang: Some("rust".into()),
                    text: "x\r\ny\rz".into(),
                })),
                "```rust\nx\ny\nz\n```\n",
            ),
            (
                IrEvent::Block(block(BlockKind::Quote {
                    blocks: vec![para("q1\r\nq2\rq3")],
                })),
                "> q1\n> q2\n> q3\n",
            ),
            (
                IrEvent::Block(block(BlockKind::Image {
                    src: "a\r\nb.png".into(),
                    alt: "p\r\nic".into(),
                })),
                "![p\nic](a\nb.png)\n",
            ),
            (
                IrEvent::Block(block(BlockKind::Unknown {
                    raw: "x\r\ny\rz".into(),
                    hint: Some("h\r".into()),
                })),
                "x\ny\nz\n",
            ),
            (
                IrEvent::Block(block(BlockKind::Paragraph {
                    spans: vec![Span::Link {
                        href: "http://x\r\ny".into(),
                        spans: vec![Span::Text("t\r\nu".into())],
                    }],
                })),
                "[t\nu](http://x\ny)\n",
            ),
            (
                chunk(0, true, true, &["h1\r\nh2"], &[&["a\rb"]]),
                "| h1<br>h2 |\n| --- |\n| a<br>b |\n",
            ),
        ];

        for (event, expected) in cases {
            let (output, stats) = render_events(vec![event.clone()]);
            assert!(
                !output.contains('\r'),
                "CR leaked from {event:?}: {output:?}"
            );
            assert_eq!(output, expected, "wrong output for {event:?}");
            assert_eq!(stats.bytes_written, output.len() as u64);
        }
    }

    #[test]
    fn multiline_table_cells_use_br_and_keep_columns() {
        let table = block(BlockKind::Table {
            header: text_spans(&["A\r\nB", "C"]),
            rows: vec![
                vec![
                    Span::Text("line one\r\nline two\nline three".into()),
                    Span::Code("a\r\nb|c".into()),
                ],
                vec![
                    Span::Bold(vec![Span::Text("x\ry".into())]),
                    Span::Link {
                        href: "http://x/y|z\r\nw".into(),
                        spans: vec![Span::Text("l|1\r\nl2".into())],
                    },
                ],
            ],
            align: vec![Align::None, Align::None],
        });
        let (output, _) = render_events(vec![IrEvent::Block(table)]);
        assert_eq!(
            output,
            "| A<br>B | C |\n\
             | --- | --- |\n\
             | line one<br>line two<br>line three | `a<br>b\\|c` |\n\
             | **x<br>y** | [l\\|1<br>l2](http://x/y\\|z<br>w) |\n"
        );
        assert!(!output.contains('\r'));
        for line in output.lines() {
            assert!(line.starts_with('|') && line.ends_with('|'), "{line:?}");
            assert_eq!(
                count_unescaped_pipes(line),
                3,
                "broken column count in {line:?}"
            );
        }
    }

    #[test]
    fn chunked_table_with_multiline_cells_matches_complete_table() {
        let header = text_spans(&["H\r\n1", "H2"]);
        let rows: Vec<Vec<Span>> = vec![
            vec![Span::Text("a\r\nb".into()), Span::Code("c\rd|e".into())],
            vec![Span::Text("f\n".into()), Span::Text("g".into())],
            vec![Span::Text("h".into()), Span::Text("i\rj".into())],
        ];
        let complete = IrEvent::Block(block(BlockKind::Table {
            header: header.clone(),
            rows: rows.clone(),
            align: vec![Align::None; 2],
        }));
        let chunks = (0..3).map(|index| {
            IrEvent::TableChunk(TableChunk {
                table_id: 0,
                source: SourceKind::Native,
                header: header.clone(),
                rows: vec![rows[index].clone()],
                align: vec![Align::None; 2],
                is_first: index == 0,
                is_last: index == 2,
                annotations: Annotations::new(),
            })
        });

        let (whole, _) = render_events(vec![complete]);
        let (streamed, _) = render_events(chunks.collect());
        assert!(!whole.contains('\r') && !streamed.contains('\r'));
        assert_eq!(streamed, whole);
        assert_eq!(
            whole,
            "| H<br>1 | H2 |\n| --- | --- |\n\
             | a<br>b | `c<br>d\\|e` |\n| f<br> | g |\n| h | i<br>j |\n"
        );
    }

    #[test]
    fn stats_count_blocks_tables_rows_and_written_bytes() {
        let events = vec![
            IrEvent::Block(block(BlockKind::Rule)),
            chunk(0, true, false, &["a"], &[&["1"], &["2"]]),
            chunk(0, false, true, &["a"], &[&["3"]]),
            IrEvent::Block(block(BlockKind::Table {
                header: text_spans(&["h"]),
                rows: rows(&[&["x"], &["y"]]),
                align: vec![Align::None],
            })),
        ];
        let (output, stats) = render_events(events);
        assert_eq!(stats.blocks, 2);
        assert_eq!(stats.tables, 2);
        assert_eq!(stats.table_rows, 5);
        assert_eq!(stats.bytes_written, output.len() as u64);
    }

    #[test]
    fn renderer_is_lazy_and_does_not_flush_the_writer() {
        struct RecordingWriter {
            tx: mpsc::Sender<()>,
            written: usize,
            flushed: bool,
        }
        impl Write for RecordingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.tx
                    .send(())
                    .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error))?;
                self.written += buf.len();
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushed = true;
                Ok(())
            }
        }

        let (tx, rx) = mpsc::channel::<()>();
        let timed_out = std::sync::Arc::new(AtomicBool::new(false));
        let timeout_flag = timed_out.clone();
        let events = [
            IrEvent::Block(para("first")),
            IrEvent::Block(block(BlockKind::Rule)),
        ];
        let mut yielded = 0usize;
        let stream: IrStream = Box::new(std::iter::from_fn(move || {
            if yielded >= events.len() {
                return None;
            }
            if yielded == 1 && rx.recv_timeout(Duration::from_secs(5)).is_err() {
                timeout_flag.store(true, Ordering::SeqCst);
            }
            yielded += 1;
            Some(ok_event(events[yielded - 1].clone()))
        }));

        let mut writer = RecordingWriter {
            tx,
            written: 0,
            flushed: false,
        };
        let stats = render(stream, &mut writer).expect("render succeeds");
        assert!(
            !timed_out.load(Ordering::SeqCst),
            "second event was produced before the writer received the first one"
        );
        assert!(writer.written > 0);
        assert_eq!(writer.written, stats.bytes_written as usize);
        assert!(!writer.flushed, "renderer must not flush a borrowed writer");
    }

    fn extend_chars(text: &str, out: &mut Vec<char>) {
        out.extend(text.chars().filter(|ch| !ch.is_whitespace()));
    }

    fn collect_span_chars(spans: &[Span], out: &mut Vec<char>) {
        for span in spans {
            match span {
                Span::Text(text) | Span::Code(text) => extend_chars(text, out),
                Span::Bold(inner) | Span::Italic(inner) => collect_span_chars(inner, out),
                Span::Link { spans, .. } => collect_span_chars(spans, out),
            }
        }
    }

    fn collect_block_chars(blocks: &[Block], out: &mut Vec<char>) {
        for current in blocks {
            match &current.kind {
                BlockKind::Heading { spans, .. } | BlockKind::Paragraph { spans } => {
                    collect_span_chars(spans, out)
                }
                BlockKind::Table { header, rows, .. } => {
                    collect_span_chars(header, out);
                    for row in rows {
                        for cell in row {
                            collect_span_chars(std::slice::from_ref(cell), out);
                        }
                    }
                }
                BlockKind::List { items, .. } => {
                    for item in items {
                        collect_block_chars(&item.blocks, out);
                    }
                }
                BlockKind::CodeBlock { text, .. } => extend_chars(text, out),
                BlockKind::Quote { blocks } => collect_block_chars(blocks, out),
                BlockKind::Rule | BlockKind::Image { .. } => {}
                BlockKind::Unknown { raw, .. } => extend_chars(raw, out),
            }
        }
    }

    fn count_unescaped_pipes(line: &str) -> usize {
        line.char_indices()
            .filter(|(index, ch)| *ch == '|' && !line[..*index].ends_with('\\'))
            .count()
    }

    fn is_subsequence(needle: &[char], haystack: &[char]) -> bool {
        let mut position = 0usize;
        for expected in needle {
            match haystack[position..].iter().position(|ch| ch == expected) {
                Some(offset) => position += offset + 1,
                None => return false,
            }
        }
        true
    }

    fn arb_char() -> impl Strategy<Value = char> {
        prop_oneof![
            12 => prop::char::range('a', 'z'),
            6 => prop::char::range('а', 'я'),
            4 => prop_oneof![Just('🎉'), Just('😀'), Just('🦀')],
            10 => prop_oneof![
                Just('*'), Just('_'), Just('|'), Just('#'), Just('<'), Just('>'), Just('\\'),
                Just('&'), Just(' '), Just('\t'), Just('\n'), Just('\r'),
            ],
        ]
    }

    fn arb_text() -> impl Strategy<Value = String> {
        proptest::collection::vec(arb_char(), 0..12).prop_map(|chars| chars.into_iter().collect())
    }

    fn arb_code_text() -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![
                12 => prop::char::range('a', 'z'),
                6 => prop::char::range('а', 'я'),
                4 => prop_oneof![Just('🎉'), Just('😀')],
                8 => prop_oneof![
                    Just('`'), Just('\\'), Just('#'), Just('|'), Just(' '), Just('\t'),
                    Just('\n'), Just('\r'),
                ],
            ],
            0..16,
        )
        .prop_map(|chars| chars.into_iter().collect())
    }

    fn arb_span() -> impl Strategy<Value = Span> {
        let leaf = prop_oneof![
            arb_text().prop_map(Span::Text),
            arb_text().prop_map(Span::Code),
        ];
        leaf.prop_recursive(2, 2, 2, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 1..3).prop_map(Span::Bold),
                proptest::collection::vec(inner.clone(), 1..3).prop_map(Span::Italic),
                (arb_text(), proptest::collection::vec(inner, 1..2))
                    .prop_map(|(href, spans)| { Span::Link { href, spans } }),
            ]
        })
    }

    fn arb_spans() -> impl Strategy<Value = Vec<Span>> {
        proptest::collection::vec(arb_span(), 0..3)
    }

    fn arb_align() -> impl Strategy<Value = Align> {
        prop_oneof![
            Just(Align::None),
            Just(Align::Left),
            Just(Align::Center),
            Just(Align::Right),
        ]
    }

    fn arb_table() -> impl Strategy<Value = BlockKind> {
        (
            arb_spans(),
            proptest::collection::vec(arb_spans(), 0..3),
            proptest::collection::vec(arb_align(), 0..4),
        )
            .prop_map(|(header, rows, align)| BlockKind::Table {
                header,
                rows,
                align,
            })
    }

    fn arb_block_kind() -> impl Strategy<Value = BlockKind> {
        let leaf = prop_oneof![
            (0u8..9, arb_spans()).prop_map(|(level, spans)| BlockKind::Heading { level, spans }),
            arb_spans().prop_map(|spans| BlockKind::Paragraph { spans }),
            arb_table(),
            proptest::collection::vec(
                (arb_text(), proptest::option::of(any::<bool>()), 0u8..2),
                0..3,
            )
            .prop_map(|items| BlockKind::List {
                ordered: false,
                start: 1,
                items: items
                    .into_iter()
                    .map(|(text, task, depth)| ListItem {
                        depth,
                        task,
                        blocks: vec![para(&text)],
                    })
                    .collect(),
            }),
            arb_code_text().prop_map(|text| BlockKind::CodeBlock { lang: None, text }),
            Just(BlockKind::Rule),
            (arb_text(), arb_text()).prop_map(|(src, alt)| BlockKind::Image { src, alt }),
            arb_text().prop_map(|raw| BlockKind::Unknown { raw, hint: None }),
        ];
        leaf.prop_recursive(2, 2, 1, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..2).prop_map(|blocks| {
                    BlockKind::Quote {
                        blocks: blocks.into_iter().map(block).collect(),
                    }
                }),
                (
                    proptest::collection::vec(inner, 0..3),
                    any::<bool>(),
                    0u32..4
                )
                    .prop_map(|(blocks, ordered, start)| BlockKind::List {
                        ordered,
                        start,
                        items: blocks
                            .into_iter()
                            .map(|kind| ListItem {
                                depth: 0,
                                task: None,
                                blocks: vec![block(kind)],
                            })
                            .collect(),
                    }),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn ir_to_markdown_preserves_non_whitespace_chars(
            kinds in proptest::collection::vec(arb_block_kind(), 0..6)
        ) {
            let blocks: Vec<Block> = kinds.into_iter().map(block).collect();
            let mut expected = Vec::new();
            collect_block_chars(&blocks, &mut expected);

            let events: Vec<IrEvent> = blocks.iter().cloned().map(IrEvent::Block).collect();
            let mut output = Vec::new();
            render(Box::new(events.into_iter().map(ok_event)), &mut output)
                .expect("rendering arbitrary blocks must not fail");
            let markdown = String::from_utf8(output).expect("markdown must be utf8");
            prop_assert!(!markdown.contains('\r'), "CR leaked into {markdown:?}");
            let actual: Vec<char> = markdown.chars().filter(|ch| !ch.is_whitespace()).collect();
            prop_assert!(is_subsequence(&expected, &actual));
        }

        #[test]
        fn multiline_table_rows_never_split(kind in arb_table()) {
            let (markdown, _) = render_events(vec![IrEvent::Block(block(kind))]);
            prop_assert!(!markdown.contains('\r'));
            let mut expected_pipes = None;
            for line in markdown.lines() {
                let pipes = count_unescaped_pipes(line);
                match expected_pipes {
                    None => expected_pipes = Some(pipes),
                    Some(count) => {
                        prop_assert_eq!(pipes, count, "table row broke: {:?}", markdown)
                    }
                }
            }
        }
    }
}
