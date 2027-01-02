//! Internal tier 0/1 table detector over delimiter-separated text lines.
//!
//! Candidate lines are found with `memchr3` over `|`, `\t` and `;`; a candidate
//! needs at least three cells (or two when framed by outer `|` pipes), so `\|`
//! does not count as a delimiter. Outer pipe framing (`| a | b |`) is stripped
//! before splitting so that the framing pipes never become empty columns.
//! A table is a run of at least three consecutive, non-empty candidate lines
//! with the same column count; a blank line or a non-candidate closes the run,
//! which is why two tables need an intervening paragraph or blank line.
//!
//! A pipe separator row such as `| --- | :---: |` is consumed as markup only
//! in row 1 (after a header) or row 0 (headerless); elsewhere it is ordinary
//! data. Its `:`-marks become [`Align`] values and the row is kept verbatim in
//! `annotations["source_syntax"]`. Without a separator the first textual row
//! becomes the header only when numeric/date values occur in at least half of
//! the data rows of some non-empty header column; otherwise the table is
//! headerless and carries `has_header = false`. Cell text is split on
//! unescaped delimiters and trimmed of whitespace; for `|` the backslash of
//! `\|` is deliberately kept in the cell text so no non-whitespace source
//! character is lost (§2.5 of the MVP contract). Rows are padded to the table
//! width and emitted as streamed [`TableChunk`] events that repeat `header`
//! and `align` and respect `is_first`/`is_last`.
//!
//! Structural syntax is recorded once per table as compact O(1) annotations
//! instead of copying every source line into every chunk:
//! `table_delimiter` (the delimiter character), `table_outer_pipes` (whether
//! every row was framed by outer `|`), `table_escaped_pipes` (whether `\|`
//! occurred) and `table_lines` (number of source lines in the initial
//! confirmation window). Together with `source_syntax` for the separator row,
//! these describe the delimiter, framing and escaping policy of the detected
//! syntax without duplicating cell text.
//!
//! [`Session`] continues a confirmed table across consecutive line windows,
//! emitting full chunks as soon as they fill and closing the table with a
//! single `is_last` when a real boundary is reached. Because every chunk must
//! carry identical metadata, `header`, `align` and annotations are frozen from
//! the confirmation window rather than accumulated over the whole table.
//!
//! Scope is tier 0/1: the caller's [`Cascade`] supplies sensitivity thresholds,
//! [`DocProfile`]-aware confidence and versioned evidence. X-coordinate
//! clustering and ragged-grid repair belong to tier 2.

use std::collections::VecDeque;

use memchr::memchr3;

use oryamd_core::{
    Align, AnnotationValue, Annotations, IrEvent, SourceKind, Span, TableChunk,
    ANNOTATION_HAS_HEADER, ANNOTATION_SOURCE_SYNTAX, MAX_COLUMNS,
};

use crate::cascade::Cascade;
#[cfg(test)]
use crate::rules::{detection, Detection};
use crate::rules::{
    with_evidence, RULE_TABLE_CONSISTENT, RULE_TABLE_SEPARATOR, TABLE_CONFIDENCE,
    TABLE_CONFIDENCE_MAX, TABLE_ROW_BONUS, TABLE_SEPARATOR_BONUS,
};

const DELIMITERS: &[u8] = b"|\t;";
const ANNOTATION_TABLE_DELIMITER: &str = "table_delimiter";
const ANNOTATION_TABLE_OUTER_PIPES: &str = "table_outer_pipes";
const ANNOTATION_TABLE_ESCAPED_PIPES: &str = "table_escaped_pipes";
const ANNOTATION_TABLE_LINES: &str = "table_lines";

#[derive(Clone, Debug)]
struct ParsedRow<'a> {
    cells: Vec<String>,
    outer_pipes: bool,
    escaped_pipes: usize,
    raw: &'a str,
}

fn ends_with_unescaped_pipe(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.last() != Some(&b'|') {
        return false;
    }
    let mut backslashes = 0usize;
    let mut index = bytes.len() - 1;
    while index > 0 && bytes[index - 1] == b'\\' {
        backslashes += 1;
        index -= 1;
    }
    backslashes % 2 == 0
}

/// Splits a line on unescaped delimiters and returns the number of `\|` escapes.
///
/// Policy: `\|` is retained verbatim in the cell text (both `\` and `|`), so
/// the escape is documented in the IR and no source character is dropped.
/// Backslash runs follow the same parity rule as outer-pipe framing: an even
/// number of backslashes before `|` leaves the pipe unescaped.
fn split_cells(line: &str, delimiter: u8) -> (Vec<String>, usize) {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut escaped = 0usize;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if delimiter == b'|' && ch == '\\' {
            let mut run = 1usize;
            while chars.peek() == Some(&'\\') {
                chars.next();
                run += 1;
            }
            for _ in 0..run {
                current.push('\\');
            }
            if run % 2 == 1 && chars.peek() == Some(&'|') {
                if let Some(pipe) = chars.next() {
                    current.push(pipe);
                }
                escaped += 1;
            }
        } else if (ch as u32) == u32::from(delimiter) {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_owned());
    (cells, escaped)
}

fn parse_row<'a>(line: &'a str, delimiter: u8) -> ParsedRow<'a> {
    let raw = line.trim();
    let outer_pipes = delimiter == b'|'
        && raw.starts_with('|')
        && raw.len() >= 2
        && ends_with_unescaped_pipe(raw);
    let body = if outer_pipes {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    let (cells, escaped_pipes) = split_cells(body, delimiter);
    ParsedRow {
        cells,
        outer_pipes,
        escaped_pipes,
        raw,
    }
}

fn is_candidate(row: &ParsedRow<'_>, delimiter: u8) -> bool {
    let min_cells = if delimiter == b'|' && row.outer_pipes {
        2
    } else {
        3
    };
    row.cells.len() >= min_cells
}

pub(crate) fn is_table_candidate(line: &str) -> bool {
    delimiter_for(line).is_some()
}

fn delimiter_for(line: &str) -> Option<u8> {
    memchr3(b'|', b'\t', b';', line.as_bytes())?;
    DELIMITERS.iter().copied().find(|&delimiter| {
        let row = parse_row(line, delimiter);
        is_candidate(&row, delimiter)
    })
}

fn fit_cells(cells: &[String], width: usize) -> Vec<Span> {
    (0..width)
        .map(|index| Span::Text(cells.get(index).cloned().unwrap_or_default()))
        .collect()
}

fn separator_aligns(cells: &[String]) -> Option<Vec<Align>> {
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let trimmed = cell.trim();
        let core = trimmed.strip_prefix(':').unwrap_or(trimmed);
        let core = core.strip_suffix(':').unwrap_or(core);
        if core.len() < 3 || !core.bytes().all(|byte| byte == b'-') {
            return None;
        }
        let left = trimmed.starts_with(':');
        let right = trimmed.ends_with(':');
        aligns.push(match (left, right) {
            (true, true) => Align::Center,
            (true, false) => Align::Left,
            (false, true) => Align::Right,
            (false, false) => Align::None,
        });
    }
    Some(aligns)
}

fn is_numeric_or_date(cell: &str) -> bool {
    let value = cell.trim();
    if value.is_empty() {
        return false;
    }
    for separator in ['-', '/', '.'] {
        let parts: Vec<&str> = value.split(separator).collect();
        if parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return true;
        }
    }
    let unsigned = value
        .strip_prefix('+')
        .or_else(|| value.strip_prefix('-'))
        .unwrap_or(value);
    let mut digits = 0usize;
    let mut separators = 0usize;
    for byte in unsigned.bytes() {
        match byte {
            b'0'..=b'9' => digits += 1,
            b'.' | b',' => separators += 1,
            _ => return false,
        }
    }
    digits > 0 && separators <= 1
}

fn textual(cells: &[String]) -> bool {
    let non_empty: Vec<&str> = cells
        .iter()
        .map(|cell| cell.trim())
        .filter(|cell| !cell.is_empty())
        .collect();
    non_empty
        .iter()
        .any(|cell| cell.chars().any(char::is_alphabetic))
        && !non_empty.iter().all(|cell| is_numeric_or_date(cell))
}

fn numeric_below(header: &[String], data: &[ParsedRow<'_>]) -> bool {
    if data.is_empty() {
        return false;
    }
    let threshold = data.len().div_ceil(2);
    (0..header.len()).any(|column| {
        !header[column].trim().is_empty()
            && data
                .iter()
                .filter(|row| {
                    row.cells
                        .get(column)
                        .is_some_and(|cell| is_numeric_or_date(cell))
                })
                .count()
                >= threshold
    })
}

/// Streaming table session started from the first bounded window.
///
/// `header`, `align` and the compact annotations are frozen from the initial
/// confirmation run (at most [`crate::rules::WINDOW_MAX_LINES`] lines), so every
/// chunk carries identical metadata and no full table is buffered. Only the
/// current chunk is held until a non-matching line or end of paragraph closes
/// the table with a single `is_last`.
pub(crate) struct Session {
    delimiter: u8,
    width: usize,
    header_spans: Vec<Span>,
    align: Vec<Align>,
    annotations: Annotations,
    id: u64,
    chunk_rows: usize,
    chunk_bytes: usize,
    pending: Vec<Vec<Span>>,
    pending_bytes: usize,
    emitted_first: bool,
    ready: VecDeque<IrEvent>,
}

impl Session {
    /// Confirms a table from the first window and returns the session and the
    /// number of consumed lines. Any already-full chunks are available through
    /// [`Self::take_ready`].
    pub(crate) fn start(
        lines: &[String],
        chunk_rows: usize,
        chunk_bytes: usize,
        table_id: &mut u64,
        cascade: &Cascade,
    ) -> Option<(Self, usize)> {
        let first = lines.first()?;
        if !cascade.tier0_table(first) {
            return None;
        }
        let delimiter = delimiter_for(first)?;
        let mut parsed: Vec<ParsedRow<'_>> = Vec::with_capacity(lines.len());
        parsed.push(parse_row(first, delimiter));
        let width = parsed[0].cells.len();
        if width > MAX_COLUMNS {
            return None;
        }
        while parsed.len() < lines.len() {
            let row = parse_row(&lines[parsed.len()], delimiter);
            if !is_candidate(&row, delimiter) || row.cells.len() != width {
                break;
            }
            parsed.push(row);
        }
        if parsed.len() < cascade.thresholds().min_rows.max(2) {
            return None;
        }
        let (metadata, confidence) = start_metadata(&parsed, delimiter, width, cascade)?;
        if confidence >= cascade.thresholds().accept {
            cascade.early_exit();
        }
        let id = *table_id;
        *table_id = table_id.saturating_add(1);
        let mut session = Self {
            delimiter,
            width,
            header_spans: metadata.header,
            align: metadata.align,
            annotations: metadata.annotations,
            id,
            chunk_rows: chunk_rows.max(1),
            chunk_bytes: chunk_bytes.max(1),
            pending: Vec::new(),
            pending_bytes: 0,
            emitted_first: false,
            ready: VecDeque::new(),
        };
        for cells in &metadata.data {
            session.push_cells(fit_cells(cells, width));
        }
        Some((session, parsed.len()))
    }

    /// Continues the table with one more line of the same delimiter and width.
    /// Returns `false` on a real boundary without consuming the line.
    pub(crate) fn push_line(&mut self, line: &str) -> bool {
        let row = parse_row(line, self.delimiter);
        if !is_candidate(&row, self.delimiter) || row.cells.len() != self.width {
            return false;
        }
        self.push_cells(fit_cells(&row.cells, self.width));
        true
    }

    /// Drains chunks that became full while pushing rows.
    pub(crate) fn take_ready(&mut self) -> Vec<IrEvent> {
        self.ready.drain(..).collect()
    }

    /// Closes the table with exactly one `is_last` chunk.
    pub(crate) fn finish(mut self) -> Vec<IrEvent> {
        if !self.pending.is_empty() || !self.emitted_first {
            self.emit_chunk(true);
        }
        self.ready.into_iter().collect()
    }

    fn push_cells(&mut self, cells: Vec<Span>) {
        let bytes = spans_bytes(&cells);
        if !self.pending.is_empty()
            && (self.pending.len() >= self.chunk_rows
                || self.pending_bytes.saturating_add(bytes) > self.chunk_bytes)
        {
            self.emit_chunk(false);
        }
        self.pending_bytes = self.pending_bytes.saturating_add(bytes);
        self.pending.push(cells);
    }

    fn emit_chunk(&mut self, is_last: bool) {
        let rows = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;
        let is_first = !self.emitted_first;
        self.emitted_first = true;
        self.ready.push_back(IrEvent::TableChunk(TableChunk {
            table_id: self.id,
            source: SourceKind::Detected,
            header: self.header_spans.clone(),
            rows,
            align: self.align.clone(),
            is_first,
            is_last,
            annotations: self.annotations.clone(),
        }));
    }
}

#[cfg(test)]
pub(crate) fn detect(
    lines: &[String],
    chunk_rows: usize,
    chunk_bytes: usize,
    table_id: &mut u64,
) -> Option<Detection> {
    use std::sync::Arc;

    use oryamd_core::DetectCfg;

    use crate::cascade::CascadeCounters;

    let cascade = Cascade::new(DetectCfg::default(), Arc::new(CascadeCounters::default()));
    let (session, consumed) = Session::start(lines, chunk_rows, chunk_bytes, table_id, &cascade)?;
    Some(detection(session.finish(), consumed))
}

struct StartMetadata {
    header: Vec<Span>,
    align: Vec<Align>,
    annotations: Annotations,
    data: Vec<Vec<String>>,
}

fn start_metadata(
    run: &[ParsedRow<'_>],
    delimiter: u8,
    width: usize,
    cascade: &Cascade,
) -> Option<(StartMetadata, f64)> {
    let separator: Option<usize> = if run.len() >= 2
        && separator_aligns(&run[1].cells).is_some_and(|aligns| aligns.len() == width)
    {
        Some(1)
    } else if separator_aligns(&run[0].cells).is_some_and(|aligns| aligns.len() == width) {
        Some(0)
    } else {
        None
    };

    let (header, data, has_header, syntax, align) = match separator {
        Some(1) => {
            let header = Some(run[0].cells.clone());
            let data: Vec<Vec<String>> = run[2..].iter().map(|row| row.cells.clone()).collect();
            let aligns = separator_aligns(&run[1].cells).unwrap_or_default();
            (header, data, true, Some(run[1].raw.to_owned()), aligns)
        }
        Some(0) => {
            let data: Vec<Vec<String>> = run[1..].iter().map(|row| row.cells.clone()).collect();
            let aligns = separator_aligns(&run[0].cells).unwrap_or_default();
            (None, data, false, Some(run[0].raw.to_owned()), aligns)
        }
        None => {
            let has_header = textual(&run[0].cells) && numeric_below(&run[0].cells, &run[1..]);
            let header = has_header.then(|| run[0].cells.clone());
            let data: Vec<Vec<String>> = (if has_header { &run[1..] } else { run })
                .iter()
                .map(|row| row.cells.clone())
                .collect();
            (header, data, has_header, None, vec![Align::None; width])
        }
        Some(_) => unreachable!("separator is only accepted at row 0 or 1"),
    };

    let header_spans = header
        .map(|cells| fit_cells(&cells, width))
        .unwrap_or_default();
    let extra_rows = data.len().saturating_sub(1).min(20) as f64;
    let base_confidence = (TABLE_CONFIDENCE
        + if separator.is_some() {
            TABLE_SEPARATOR_BONUS
        } else {
            0.0
        }
        + TABLE_ROW_BONUS * extra_rows)
        .min(TABLE_CONFIDENCE_MAX);
    let rule = if separator.is_some() {
        RULE_TABLE_SEPARATOR
    } else {
        RULE_TABLE_CONSISTENT
    };
    let (confidence, evidence) =
        cascade.tier1_table_evidence(delimiter, base_confidence, rule, width, run.len());
    if confidence < cascade.thresholds().accept {
        return None;
    }

    let mut annotations = Annotations::new();
    with_evidence(&mut annotations, confidence, &evidence);
    if let Some(syntax) = syntax {
        annotations.insert(
            ANNOTATION_SOURCE_SYNTAX.to_owned(),
            AnnotationValue::Str(syntax),
        );
    }
    if !has_header {
        annotations.insert(
            ANNOTATION_HAS_HEADER.to_owned(),
            AnnotationValue::Bool(false),
        );
    }
    annotations.insert(
        ANNOTATION_TABLE_DELIMITER.to_owned(),
        AnnotationValue::Str(String::from(delimiter as char)),
    );
    annotations.insert(
        ANNOTATION_TABLE_OUTER_PIPES.to_owned(),
        AnnotationValue::Bool(run.iter().all(|row| row.outer_pipes)),
    );
    annotations.insert(
        ANNOTATION_TABLE_ESCAPED_PIPES.to_owned(),
        AnnotationValue::Bool(run.iter().any(|row| row.escaped_pipes > 0)),
    );
    // Compact metadata from the confirmation window: identical in every chunk,
    // independent of the final table length (bf-05 streaming).
    annotations.insert(
        ANNOTATION_TABLE_LINES.to_owned(),
        AnnotationValue::Int(run.len() as i64),
    );
    Some((
        StartMetadata {
            header: header_spans,
            align,
            annotations,
            data,
        },
        confidence,
    ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use oryamd_core::{TableChunkValidator, ANNOTATION_CONFIDENCE, ANNOTATION_RULE};

    fn lines(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn table_events(detection: &Detection) -> Vec<&TableChunk> {
        detection
            .events
            .iter()
            .map(|event| match event {
                IrEvent::TableChunk(chunk) => chunk,
                other => panic!("expected chunk, got {other:?}"),
            })
            .collect()
    }

    fn validate_detection(detection: &Detection) {
        let mut validator = TableChunkValidator::new();
        for event in &detection.events {
            validator.validate(event).expect("valid chunk protocol");
        }
        validator.finish().expect("table closed");
    }

    fn cell_text(span: &Span) -> &str {
        match span {
            Span::Text(text) | Span::Code(text) => text.as_str(),
            _ => panic!("expected text span"),
        }
    }

    #[test]
    fn pipe_table_separator_is_not_a_data_row() {
        let input = lines(&[
            "Name | Age | City",
            "--- | --- | :---:",
            "Alice | 30 | NY",
            "Bob | 25 | LA",
        ]);
        let mut id = 0;
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].is_first && chunks[0].is_last);
        assert_eq!(chunks[0].header.len(), 3);
        assert_eq!(chunks[0].rows.len(), 2);
        assert_eq!(chunks[0].align[2], Align::Center);
        assert_eq!(found.consumed, 4);
        assert_eq!(id, 1);
        let confidence = match chunks[0].annotations.get(ANNOTATION_CONFIDENCE) {
            Some(AnnotationValue::Float(value)) => *value,
            _ => 0.0,
        };
        assert!(confidence > 0.7);
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_SOURCE_SYNTAX),
            Some(&AnnotationValue::Str("--- | --- | :---:".into()))
        );
        validate_detection(&found);
    }

    #[test]
    fn outer_pipes_do_not_create_empty_columns() {
        let input = lines(&["| a | b |", "| --- | :---: |", "| 1 | 2 |", "| 3 | 4 |"]);
        let mut id = 0;
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("2-column table");
        let chunks = table_events(&found);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].header.len(), 2);
        assert_eq!(
            chunks[0].header.iter().map(cell_text).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert_eq!(chunks[0].align, vec![Align::None, Align::Center]);
        assert_eq!(chunks[0].rows.len(), 2);
        assert_eq!(
            chunks[0].rows[0].iter().map(cell_text).collect::<Vec<_>>(),
            vec!["1", "2"]
        );
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_SOURCE_SYNTAX),
            Some(&AnnotationValue::Str("| --- | :---: |".into()))
        );
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_TABLE_OUTER_PIPES),
            Some(&AnnotationValue::Bool(true))
        );
        validate_detection(&found);
    }

    #[test]
    fn outer_pipes_without_separator_infer_header() {
        let input = lines(&["| Name | Age |", "| Alice | 30 |", "| Bob | 25 |"]);
        let mut id = 0;
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("header inferred");
        let chunks = table_events(&found);
        assert_eq!(
            chunks[0].header.iter().map(cell_text).collect::<Vec<_>>(),
            vec!["Name", "Age"]
        );
        assert_eq!(chunks[0].rows.len(), 2);
        assert!(!chunks[0].annotations.contains_key(ANNOTATION_HAS_HEADER));
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str(RULE_TABLE_CONSISTENT.into()))
        );
        validate_detection(&found);
    }

    #[test]
    fn tsv_and_semicolon_tables() {
        for delimiter in ["\t", ";"] {
            let header = format!("a{delimiter}b{delimiter}c");
            let row1 = format!("1{delimiter}2{delimiter}3");
            let row2 = format!("4{delimiter}5{delimiter}6");
            let input = vec![header, row1, row2];
            let mut id = 0;
            let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
            let chunks = table_events(&found);
            assert_eq!(chunks[0].rows.len(), 2);
            assert_eq!(
                chunks[0].annotations.get(ANNOTATION_TABLE_DELIMITER),
                Some(&AnnotationValue::Str(delimiter.into()))
            );
            validate_detection(&found);
        }
    }

    #[test]
    fn numeric_rows_without_separator_infer_header() {
        let input = lines(&["Name Age City", "Alice 30 NY", "Bob 25 LA"]);
        let mut id = 0;
        assert!(detect(&input, 4096, 1024 * 1024, &mut id).is_none());

        let input = lines(&["Name;Age;City", "Alice;30;NY", "Bob;25;LA"]);
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert_eq!(chunks[0].header.len(), 3);
        assert!(chunks[0].rows.len() >= 2);
        validate_detection(&found);
    }

    #[test]
    fn short_and_inconsistent_runs_are_not_tables() {
        let mut id = 0;
        assert!(detect(&lines(&["a|b", "1|2"]), 4096, 1024 * 1024, &mut id).is_none());
        assert!(detect(&lines(&["a|b", "1|2|3", "c|d"]), 4096, 1024 * 1024, &mut id).is_none());
        assert!(detect(
            &lines(&["| a | b |", "| 1 | 2 |"]),
            4096,
            1024 * 1024,
            &mut id
        )
        .is_none());
    }

    #[test]
    fn chunking_repeats_header_and_align() {
        let input = lines(&[
            "Name|Age|City",
            "---|---|---",
            "Alice|30|NY",
            "Bob|25|LA",
            "Eve|40|SF",
        ]);
        let mut id = 0;
        let found = detect(&input, 2, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].is_first && !chunks[0].is_last);
        assert!(!chunks[1].is_first && chunks[1].is_last);
        assert_eq!(chunks[0].header, chunks[1].header);
        assert_eq!(chunks[0].align, chunks[1].align);
        validate_detection(&found);
    }

    #[test]
    fn escaped_pipe_is_preserved_in_cell_text() {
        let input = lines(&["a|b|c", "---|---|---", "x\\|y|z|w", "p|q|r"]);
        let mut id = 0;
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert_eq!(cell_text(&chunks[0].rows[0][0]), "x\\|y");
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_TABLE_ESCAPED_PIPES),
            Some(&AnnotationValue::Bool(true))
        );

        let framed = lines(&["| a | b |", "| --- | --- |", "| x\\|y | z |", "| p | q |"]);
        let mut id = 0;
        let found = detect(&framed, 4096, 1024 * 1024, &mut id).expect("framed table");
        let chunks = table_events(&found);
        assert_eq!(chunks[0].header.len(), 2);
        assert_eq!(cell_text(&chunks[0].rows[0][0]), "x\\|y");
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_TABLE_ESCAPED_PIPES),
            Some(&AnnotationValue::Bool(true))
        );
        validate_detection(&found);
    }

    #[test]
    fn memchr3_is_used_for_signature_detection() {
        assert_eq!(memchr3(b'|', b'\t', b';', b"a|b"), Some(1));
        assert!(is_table_candidate("a|b|c"));
        assert!(is_table_candidate("| a | b |"));
        assert!(!is_table_candidate("a|b"));
        assert!(!is_table_candidate("plain text"));
    }

    #[test]
    fn separator_marks_all_align_variants() {
        let input = lines(&[
            "a|b|c|d|e",
            ":---|---|:---:|---:|---",
            "1|2|3|4|5",
            "6|7|8|9|10",
        ]);
        let mut id = 0;
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert_eq!(
            chunks[0].align,
            vec![
                Align::Left,
                Align::None,
                Align::Center,
                Align::Right,
                Align::None,
            ]
        );
        assert_eq!(chunks[0].rows.len(), 2);
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str(RULE_TABLE_SEPARATOR.into()))
        );
        validate_detection(&found);
    }

    #[test]
    fn separator_is_recognized_only_in_row_0_or_1() {
        let headerless = lines(&["| --- | :---: |", "| 1 | 2 |", "| 3 | 4 |"]);
        let mut id = 0;
        let found = detect(&headerless, 4096, 1024 * 1024, &mut id).expect("headerless table");
        let chunks = table_events(&found);
        assert!(chunks[0].header.is_empty());
        assert_eq!(chunks[0].align, vec![Align::None, Align::Center]);
        assert_eq!(chunks[0].rows.len(), 2);
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_HAS_HEADER),
            Some(&AnnotationValue::Bool(false))
        );
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_SOURCE_SYNTAX),
            Some(&AnnotationValue::Str("| --- | :---: |".into()))
        );
        validate_detection(&found);

        let misplaced = lines(&["a|b|c", "1|2|3", "---|---|---", "4|5|6"]);
        let mut id = 0;
        let found = detect(&misplaced, 4096, 1024 * 1024, &mut id).expect("consistent table");
        let chunks = table_events(&found);
        assert!(!chunks[0].annotations.contains_key(ANNOTATION_SOURCE_SYNTAX));
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str(RULE_TABLE_CONSISTENT.into()))
        );
        assert_eq!(
            chunks[0]
                .rows
                .iter()
                .map(|row| row[0].clone())
                .collect::<Vec<_>>(),
            vec![
                Span::Text("1".into()),
                Span::Text("---".into()),
                Span::Text("4".into())
            ]
        );
        validate_detection(&found);
    }

    #[test]
    fn separator_requires_three_hyphens_and_edge_colons() {
        let short = lines(&["a|b|c", "---|--|---", "1|2|3", "4|5|6"]);
        let mut id = 0;
        let found = detect(&short, 4096, 1024 * 1024, &mut id).expect("table");
        assert_eq!(
            table_events(&found)[0].annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str(RULE_TABLE_CONSISTENT.into()))
        );

        let doubled_colons = lines(&["a|b|c", "::---::|---|:---:", "1|2|3", "4|5|6"]);
        let mut id = 0;
        let found = detect(&doubled_colons, 4096, 1024 * 1024, &mut id).expect("table");
        assert_eq!(
            table_events(&found)[0].annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str(RULE_TABLE_CONSISTENT.into()))
        );
    }

    #[test]
    fn header_heuristic_is_column_aware_and_allows_empty_cells() {
        let empty_header_cell = lines(&["| | b | c |", "| 1 | 30 | x |", "| 2 | 25 | y |"]);
        let mut id = 0;
        let found = detect(&empty_header_cell, 4096, 1024 * 1024, &mut id).expect("header found");
        let chunks = table_events(&found);
        assert_eq!(
            chunks[0].header.iter().map(cell_text).collect::<Vec<_>>(),
            vec!["", "b", "c"]
        );
        assert_eq!(chunks[0].rows.len(), 2);

        let dates = lines(&[
            "| Name | Date |",
            "| Alice | 2024-01-31 |",
            "| Bob | 31.12.2024 |",
        ]);
        let mut id = 0;
        let found = detect(&dates, 4096, 1024 * 1024, &mut id).expect("header found");
        assert_eq!(table_events(&found)[0].header.len(), 2);

        let numbers_in_other_columns =
            lines(&["| Name | | |", "| Alice | 30 | 40 |", "| Bob | 25 | 35 |"]);
        let mut id = 0;
        let found = detect(&numbers_in_other_columns, 4096, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert!(chunks[0].header.is_empty());
        assert_eq!(chunks[0].rows.len(), 3);
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_HAS_HEADER),
            Some(&AnnotationValue::Bool(false))
        );
    }

    #[test]
    fn headerless_table_records_has_header_false() {
        let input = lines(&["1|2|3", "4|5|6", "7|8|9"]);
        let mut id = 0;
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert!(chunks[0].header.is_empty());
        assert_eq!(chunks[0].rows.len(), 3);
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_HAS_HEADER),
            Some(&AnnotationValue::Bool(false))
        );
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_RULE),
            Some(&AnnotationValue::Str(RULE_TABLE_CONSISTENT.into()))
        );
        validate_detection(&found);
    }

    #[test]
    fn chunks_carry_compact_metadata_instead_of_all_lines() {
        let input = lines(&[
            "| Name | Age |",
            "| --- | ---: |",
            "| Alice | 30 |",
            "| Bob | 25 |",
            "| Eve | 40 |",
            "| Dan | 35 |",
        ]);
        let mut id = 0;
        let found = detect(&input, 1, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        assert_eq!(chunks.len(), 4);
        for chunk in chunks {
            assert!(!chunk.annotations.contains_key("original_table_lines"));
            assert_eq!(
                chunk.annotations.get(ANNOTATION_TABLE_DELIMITER),
                Some(&AnnotationValue::Str("|".into()))
            );
            assert_eq!(
                chunk.annotations.get(ANNOTATION_TABLE_OUTER_PIPES),
                Some(&AnnotationValue::Bool(true))
            );
            assert_eq!(
                chunk.annotations.get(ANNOTATION_TABLE_ESCAPED_PIPES),
                Some(&AnnotationValue::Bool(false))
            );
            assert_eq!(
                chunk.annotations.get(ANNOTATION_TABLE_LINES),
                Some(&AnnotationValue::Int(6))
            );
            assert_eq!(
                chunk.annotations.get(ANNOTATION_SOURCE_SYNTAX),
                Some(&AnnotationValue::Str("| --- | ---: |".into()))
            );
            let annotation_bytes: usize = chunk
                .annotations
                .iter()
                .map(|(key, value)| key.len() + format!("{value:?}").len())
                .sum();
            // Fixed-size compact metadata + versioned evidence (independent of
            // the number of source lines in the table).
            assert!(
                annotation_bytes < 640,
                "annotations grew with table: {annotation_bytes}"
            );
        }
        validate_detection(&found);
    }

    #[test]
    fn session_continues_across_windows_with_frozen_metadata() {
        let mut lines = lines(&["Name|Value|Unit", "---|---:|---", "r1|1|u"]);
        for index in 3..22 {
            lines.push(format!("r{index}|{index}|u"));
        }
        use crate::cascade::{Cascade, CascadeCounters};
        use oryamd_core::DetectCfg;
        use std::sync::Arc;

        let mut id = 0;
        let cascade = Cascade::new(DetectCfg::default(), Arc::new(CascadeCounters::default()));
        let (mut session, consumed) =
            Session::start(&lines[..3], 2, 1024 * 1024, &mut id, &cascade).unwrap();
        assert_eq!(consumed, 3);
        let mut events = session.take_ready();
        for line in &lines[3..] {
            assert!(session.push_line(line), "same width must continue table");
            events.extend(session.take_ready());
        }
        events.extend(session.finish());

        assert_eq!(id, 1);
        let chunks: Vec<&TableChunk> = events
            .iter()
            .map(|event| match event {
                IrEvent::TableChunk(chunk) => chunk,
                other => panic!("expected chunk, got {other:?}"),
            })
            .collect();
        assert!(chunks.len() >= 2);
        assert_eq!(chunks.iter().filter(|c| c.is_first).count(), 1);
        assert_eq!(chunks.iter().filter(|c| c.is_last).count(), 1);
        assert_eq!(chunks.iter().map(|c| c.rows.len()).sum::<usize>(), 20);
        for chunk in &chunks {
            assert_eq!(chunk.table_id, 0);
            assert_eq!(chunk.header, chunks[0].header);
            assert_eq!(chunk.align, chunks[0].align);
            assert_eq!(chunk.annotations, chunks[0].annotations);
            assert_eq!(
                chunk.annotations.get(ANNOTATION_TABLE_LINES),
                Some(&AnnotationValue::Int(3))
            );
        }
        let mut validator = TableChunkValidator::new();
        for event in &events {
            validator.validate(event).expect("valid chunk protocol");
        }
        validator.finish().expect("table closed");
    }

    #[test]
    fn confidence_clears_documented_threshold() {
        assert_eq!(
            crate::rules::thresholds_for(oryamd_core::TableSensitivity::Normal).accept,
            0.72
        );
        for input in [
            lines(&["Name|Age|City", "---|---|---", "Alice|30|NY", "Bob|25|LA"]),
            lines(&["1|2|3", "4|5|6", "7|8|9"]),
        ] {
            let mut id = 0;
            let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
            for chunk in table_events(&found) {
                let confidence = match chunk.annotations.get(ANNOTATION_CONFIDENCE) {
                    Some(AnnotationValue::Float(value)) => *value,
                    other => panic!("missing confidence: {other:?}"),
                };
                assert!(
                    confidence
                        >= crate::rules::thresholds_for(oryamd_core::TableSensitivity::Normal)
                            .accept,
                    "{confidence}"
                );
                assert!(confidence <= TABLE_CONFIDENCE_MAX, "{confidence}");
            }
        }
    }
}
