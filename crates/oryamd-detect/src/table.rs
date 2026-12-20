//! Internal tier 0/1 table detector over delimiter-separated text lines.

use memchr::memchr3;

use oryamd_core::{
    Align, AnnotationValue, Annotations, IrEvent, Span, TableChunk, ANNOTATION_HAS_HEADER,
    ANNOTATION_SOURCE_SYNTAX, MAX_COLUMNS,
};

use crate::rules::{
    detection, with_detection, Detection, RULE_TABLE_CONSISTENT, RULE_TABLE_SEPARATOR,
    TABLE_CONFIDENCE,
};

const DELIMITERS: &[u8] = b"|\t;";
const ORIGINAL_LINES: &str = "original_table_lines";

fn count_unescaped(line: &str, delimiter: u8) -> usize {
    let bytes = line.as_bytes();
    let mut count = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if delimiter == b'|'
            && bytes[index] == b'\\'
            && index + 1 < bytes.len()
            && bytes[index + 1] == b'|'
        {
            index += 2;
            continue;
        }
        if bytes[index] == delimiter {
            count += 1;
        }
        index += 1;
    }
    count
}

pub(crate) fn is_table_candidate(line: &str) -> bool {
    delimiter_for(line).is_some()
}

fn delimiter_for(line: &str) -> Option<u8> {
    memchr3(b'|', b'\t', b';', line.as_bytes())?;
    DELIMITERS
        .iter()
        .copied()
        .find(|delimiter| count_unescaped(line, *delimiter) >= 2)
}

fn split_cells(line: &str, delimiter: u8) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if delimiter == b'|' && ch == '\\' && chars.peek() == Some(&'|') {
            current.push('\\');
            if let Some(next) = chars.next() {
                current.push(next);
            }
        } else if (ch as u32) == u32::from(delimiter) {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_owned());
    cells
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

fn fit_cells(mut cells: Vec<String>, width: usize) -> Vec<Span> {
    cells.resize(width, String::new());
    cells.truncate(width);
    cells.into_iter().map(Span::Text).collect()
}

fn separator_aligns(line: &str, delimiter: u8) -> Option<Vec<Align>> {
    let cells = split_cells(line, delimiter);
    if cells.len() < 3 {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let trimmed = cell.trim();
        let core = trimmed.trim_start_matches(':').trim_end_matches(':');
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

fn textual(line: &str, delimiter: u8) -> bool {
    let cells = split_cells(line, delimiter);
    !cells.is_empty()
        && cells
            .iter()
            .any(|cell| cell.chars().any(char::is_alphabetic))
        && cells
            .iter()
            .all(|cell| !cell.chars().all(|ch| ch.is_ascii_digit()))
}

fn numeric_below(lines: &[String], delimiter: u8) -> bool {
    lines.iter().any(|line| {
        split_cells(line, delimiter)
            .iter()
            .any(|cell| cell.chars().any(|ch| ch.is_ascii_digit()))
    })
}

pub(crate) fn detect(
    lines: &[String],
    chunk_rows: usize,
    chunk_bytes: usize,
    table_id: &mut u64,
) -> Option<Detection> {
    let first = lines.first()?;
    let delimiter = delimiter_for(first)?;
    let width = count_unescaped(first, delimiter) + 1;
    if width > MAX_COLUMNS {
        return None;
    }
    let mut end = 1usize;
    while end < lines.len() && count_unescaped(&lines[end], delimiter) + 1 == width {
        end += 1;
    }
    if end < 3 {
        return None;
    }
    Some(build(
        &lines[..end],
        delimiter,
        width,
        chunk_rows.max(1),
        chunk_bytes.max(1),
        table_id,
    ))
}

fn build(
    run: &[String],
    delimiter: u8,
    width: usize,
    chunk_rows: usize,
    chunk_bytes: usize,
    table_id: &mut u64,
) -> Detection {
    let separator = run
        .iter()
        .position(|line| separator_aligns(line, delimiter).is_some_and(|a| a.len() == width));

    let (header, data_lines, has_header, syntax, align) = if let Some(index) = separator {
        let header = index.checked_sub(1).map(|header| run[header].clone());
        let data: Vec<String> = run
            .iter()
            .enumerate()
            .filter(|(position, _)| {
                Some(*position) != Some(index) && Some(*position) != index.checked_sub(1)
            })
            .map(|(_, line)| line.clone())
            .collect();
        let aligns = separator_aligns(&run[index], delimiter).unwrap_or_default();
        let has_header = header.is_some();
        (header, data, has_header, Some(run[index].clone()), aligns)
    } else {
        let header = textual(&run[0], delimiter).then(|| run[0].clone());
        let has_header = header.is_some() && numeric_below(&run[1..], delimiter);
        let header = header.filter(|_| has_header);
        let data = if has_header {
            run[1..].to_vec()
        } else {
            run.to_vec()
        };
        (header, data, has_header, None, vec![Align::None; width])
    };

    let header_spans = header
        .map(|line| fit_cells(split_cells(&line, delimiter), width))
        .unwrap_or_default();
    let rows: Vec<Vec<Span>> = data_lines
        .iter()
        .map(|line| fit_cells(split_cells(line, delimiter), width))
        .collect();
    let extra_rows = rows.len().saturating_sub(1).min(20) as f64;
    let confidence =
        (TABLE_CONFIDENCE + if separator.is_some() { 0.05 } else { 0.0 } + 0.01 * extra_rows)
            .min(0.99);

    let mut annotations = Annotations::new();
    with_detection(
        &mut annotations,
        confidence,
        if separator.is_some() {
            RULE_TABLE_SEPARATOR
        } else {
            RULE_TABLE_CONSISTENT
        },
    );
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
        ORIGINAL_LINES.to_owned(),
        AnnotationValue::List(
            run.iter()
                .map(|line| AnnotationValue::Str(line.clone()))
                .collect(),
        ),
    );

    let id = *table_id;
    *table_id = table_id.saturating_add(1);

    let mut groups: Vec<Vec<Vec<Span>>> = Vec::new();
    let mut current: Vec<Vec<Span>> = Vec::new();
    let mut current_bytes = 0usize;
    for row in rows {
        let bytes = spans_bytes(&row);
        if !current.is_empty()
            && (current.len() >= chunk_rows || current_bytes.saturating_add(bytes) > chunk_bytes)
        {
            groups.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current_bytes = current_bytes.saturating_add(bytes);
        current.push(row);
    }
    groups.push(current);

    let total = groups.len();
    let events = groups
        .into_iter()
        .enumerate()
        .map(|(index, group)| {
            IrEvent::TableChunk(TableChunk {
                table_id: id,
                source: oryamd_core::SourceKind::Detected,
                header: header_spans.clone(),
                rows: group,
                align: align.clone(),
                is_first: index == 0,
                is_last: index + 1 == total,
                annotations: annotations.clone(),
            })
        })
        .collect();
    detection(events, run.len())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let confidence = match chunks[0]
            .annotations
            .get(oryamd_core::ANNOTATION_CONFIDENCE)
        {
            Some(AnnotationValue::Float(value)) => *value,
            _ => 0.0,
        };
        assert!(confidence > 0.7);
        assert_eq!(
            chunks[0].annotations.get(ANNOTATION_SOURCE_SYNTAX),
            Some(&AnnotationValue::Str("--- | --- | :---:".into()))
        );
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
    }

    #[test]
    fn short_and_inconsistent_runs_are_not_tables() {
        let mut id = 0;
        assert!(detect(&lines(&["a|b", "1|2"]), 4096, 1024 * 1024, &mut id).is_none());
        assert!(detect(&lines(&["a|b", "1|2|3", "c|d"]), 4096, 1024 * 1024, &mut id).is_none());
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
        for chunk in chunks {
            chunk.validate().expect("valid chunk");
        }
    }

    #[test]
    fn escaped_pipe_is_preserved_in_cell_text() {
        let input = lines(&["a|b|c", "---|---|---", "x\\|y|z|w", "p|q|r"]);
        let mut id = 0;
        let found = detect(&input, 4096, 1024 * 1024, &mut id).expect("table");
        let chunks = table_events(&found);
        let first = match &chunks[0].rows[0][0] {
            Span::Text(text) => text.as_str(),
            _ => "",
        };
        assert_eq!(first, "x\\|y");
    }

    #[test]
    fn memchr3_is_used_for_signature_detection() {
        assert_eq!(memchr3(b'|', b'\t', b';', b"a|b"), Some(1));
        assert!(is_table_candidate("a|b|c"));
        assert!(!is_table_candidate("plain text"));
    }
}
