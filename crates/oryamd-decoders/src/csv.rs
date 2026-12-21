//! Streaming CSV decoder for the MVP (E2-2).

use std::io::Read;

use oryamd_core::{
    Align, Annotations, ByteSource, DecodeCfg, DecodeError, FileFormat, FormatError, IoError,
    IrEvent, IrStream, SourceKind, Span, TableChunk, MAX_COLUMNS,
};

use crate::detect::{classify_head, format_id, sniff_delimiter};
use crate::encoding::{
    decode_sample, decode_to_utf8_with_warnings, resolve_encoding, ENCODING_SAMPLE_MAX_BYTES,
};

/// Streaming decoder for delimiter-separated input.
///
/// The first record becomes the table header, every following record becomes a
/// row, and rows are emitted as bounded [`TableChunk`] events with `table_id`
/// zero. Cells keep their decoded text (including embedded newlines); ragged
/// rows are normalized without dropping characters.
pub struct CsvDecoder;

impl CsvDecoder {
    /// Creates a CSV decoder.
    pub fn new() -> Self {
        Self
    }
}

impl Default for CsvDecoder {
    fn default() -> Self {
        Self
    }
}

impl crate::Decoder for CsvDecoder {
    fn id(&self) -> &'static str {
        format_id(FileFormat::Csv)
    }

    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool {
        classify_head(head, ext).is_ok_and(|format| format == FileFormat::Csv)
    }

    fn decode(&self, mut src: ByteSource, cfg: &DecodeCfg) -> Result<IrStream, DecodeError> {
        let sample = src.read_head(ENCODING_SAMPLE_MAX_BYTES)?;
        let encoding = resolve_encoding(&cfg.encoding, &sample)?;
        let sample_text = decode_sample(&sample, encoding);
        let delimiter = sniff_delimiter(sample_text.as_bytes()).unwrap_or(b',');
        tracing::debug!(
            target: "oryamd_decoders::csv",
            delimiter = delimiter,
            "CSV delimiter selected"
        );

        let reader = decode_to_utf8_with_warnings(src, encoding);
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(delimiter)
            .quote(b'"')
            .double_quote(true)
            .from_reader(reader);

        let Some(first) = reader.records().next() else {
            return Ok(Box::new(std::iter::empty()));
        };
        let header = first
            .map_err(map_csv_error_any)?
            .iter()
            .map(|field| Span::Text(normalize_newlines(field)))
            .collect::<Vec<_>>();
        if header.len() > MAX_COLUMNS {
            return Err(DecodeError::Format(FormatError::TableLimit(format!(
                "CSV header has {} columns, limit is {}",
                header.len(),
                MAX_COLUMNS
            ))));
        }

        let align = vec![Align::None; header.len()];
        Ok(Box::new(CsvChunkIter::new(
            reader,
            header,
            align,
            cfg.table_chunk_rows,
            cfg.table_chunk_bytes,
        )))
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn row_bytes(row: &[Span]) -> usize {
    row.iter()
        .map(|span| match span {
            Span::Text(text) => text.len(),
            _ => 0,
        })
        .sum()
}

type StringRecord = csv::StringRecord;

struct CsvChunkIter<R: Read> {
    reader: csv::Reader<R>,
    header: Vec<Span>,
    align: Vec<Align>,
    row_limit: usize,
    byte_limit: usize,
    pending: Option<Vec<Span>>,
    emitted_any: bool,
    finished: bool,
    ragged_long_rows: usize,
}

impl<R: Read> CsvChunkIter<R> {
    fn new(
        reader: csv::Reader<R>,
        header: Vec<Span>,
        align: Vec<Align>,
        row_limit: usize,
        byte_limit: usize,
    ) -> Self {
        Self {
            reader,
            header,
            align,
            row_limit: row_limit.max(1),
            byte_limit: byte_limit.max(1),
            pending: None,
            emitted_any: false,
            finished: false,
            ragged_long_rows: 0,
        }
    }

    fn next_row(&mut self) -> Option<Result<Vec<Span>, DecodeError>> {
        let result = self.reader.records().next();
        result.map(|record| {
            record
                .map_err(map_csv_error_any)
                .and_then(|record| self.make_row(&record))
        })
    }

    fn make_row(&mut self, record: &StringRecord) -> Result<Vec<Span>, DecodeError> {
        let width = self.header.len();
        if width == 0 {
            return Ok(Vec::new());
        }
        let mut cells = record.iter().map(normalize_newlines).collect::<Vec<_>>();
        if cells.len() > width {
            self.ragged_long_rows += 1;
            let extra = cells.split_off(width - 1).join(" ");
            cells.push(extra);
        } else if cells.len() < width {
            cells.resize(width, String::new());
        }
        Ok(cells.into_iter().map(Span::Text).collect())
    }

    fn chunk(&self, rows: Vec<Vec<Span>>, is_first: bool, is_last: bool) -> TableChunk {
        TableChunk {
            table_id: 0,
            source: SourceKind::Native,
            header: self.header.clone(),
            rows,
            align: self.align.clone(),
            is_first,
            is_last,
            annotations: Annotations::new(),
        }
    }

    fn warn_ragged(&mut self) {
        if self.ragged_long_rows > 0 {
            tracing::warn!(
                target: "oryamd_decoders::csv",
                rows = self.ragged_long_rows,
                "overlong CSV rows were folded into the last column"
            );
            self.ragged_long_rows = 0;
        }
    }
}

fn map_csv_error_any(error: csv::Error) -> DecodeError {
    match error.into_kind() {
        csv::ErrorKind::Io(error) => DecodeError::Io(IoError::from(error)),
        kind => DecodeError::Format(FormatError::Invalid(format!("CSV parse error: {kind:?}"))),
    }
}

impl<R: Read> Iterator for CsvChunkIter<R> {
    type Item = Result<IrEvent, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }

        let mut rows = Vec::new();
        let mut bytes = 0usize;
        if let Some(row) = self.pending.take() {
            bytes += row_bytes(&row);
            rows.push(row);
        }

        loop {
            if rows.len() >= self.row_limit || bytes >= self.byte_limit {
                break;
            }
            match self.next_row() {
                Some(Ok(row)) => {
                    bytes += row_bytes(&row);
                    rows.push(row);
                }
                Some(Err(error)) => {
                    self.finished = true;
                    self.warn_ragged();
                    return Some(Err(error));
                }
                None => {
                    self.finished = true;
                    self.warn_ragged();
                    let is_first = !self.emitted_any;
                    self.emitted_any = true;
                    return Some(Ok(IrEvent::TableChunk(self.chunk(rows, is_first, true))));
                }
            }
        }

        match self.next_row() {
            None => {
                self.finished = true;
                self.warn_ragged();
                let is_first = !self.emitted_any;
                self.emitted_any = true;
                Some(Ok(IrEvent::TableChunk(self.chunk(rows, is_first, true))))
            }
            Some(Err(error)) => {
                self.finished = true;
                self.warn_ragged();
                Some(Err(error))
            }
            Some(Ok(row)) => {
                self.pending = Some(row);
                let is_first = !self.emitted_any;
                self.emitted_any = true;
                Some(Ok(IrEvent::TableChunk(self.chunk(rows, is_first, false))))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use oryamd_core::{render, Align, Block, BlockKind, EncodingChoice};
    use proptest::prelude::*;
    use tempfile::NamedTempFile;

    use super::*;
    use crate::Decoder;

    fn decode(bytes: Vec<u8>, cfg: &DecodeCfg) -> Result<Vec<IrEvent>, DecodeError> {
        CsvDecoder::new()
            .decode(ByteSource::from_cursor(bytes), cfg)
            .and_then(|stream| stream.collect())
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

    fn text_of(span: &Span) -> &str {
        match span {
            Span::Text(text) => text,
            _ => panic!("expected a text span"),
        }
    }

    fn header_values(chunk: &TableChunk) -> Vec<&str> {
        chunk.header.iter().map(text_of).collect()
    }

    fn row_values(chunk: &TableChunk) -> Vec<Vec<&str>> {
        chunk
            .rows
            .iter()
            .map(|row| row.iter().map(text_of).collect())
            .collect()
    }

    fn all_rows(events: &[IrEvent]) -> Vec<Vec<String>> {
        chunks(events)
            .into_iter()
            .flat_map(|chunk| {
                chunk
                    .rows
                    .iter()
                    .map(|row| row.iter().map(|span| text_of(span).to_owned()).collect())
                    .collect::<Vec<Vec<String>>>()
            })
            .collect()
    }

    fn render_events(events: Vec<IrEvent>) -> Vec<u8> {
        let stream: IrStream = Box::new(events.into_iter().map(Ok::<_, DecodeError>));
        let mut output = Vec::new();
        render(stream, &mut output).expect("render");
        output
    }

    fn chunked_bytes() -> Vec<u8> {
        b"h1,h2\n\"a,b\",\"line1\nline2\"\n\"say \"\"hi\"\"\",z\n".to_vec()
    }

    fn assert_decodes_to(bytes: &[u8], header: &[&str], rows: &[&[&str]]) {
        let events = decode(bytes.to_vec(), &DecodeCfg::default()).expect("decode");
        let chunk = *chunks(&events).first().expect("a chunk");
        assert_eq!(header_values(chunk), header);
        let expected: Vec<Vec<&str>> = rows.iter().map(|row| row.to_vec()).collect();
        assert_eq!(row_values(chunk), expected);
    }

    #[test]
    fn detects_all_mvp_delimiters_with_fixed_tie_break() {
        assert_decodes_to(b"a,b\nc,d\n", &["a", "b"], &[&["c", "d"]]);
        assert_decodes_to(b"a;b\nc;d\n", &["a", "b"], &[&["c", "d"]]);
        assert_decodes_to(b"a\tb\nc\td\n", &["a", "b"], &[&["c", "d"]]);
        assert_decodes_to(b"a,b;c\nd,e;f\n", &["a", "b;c"], &[&["d", "e;f"]]);
    }

    #[test]
    fn preserves_quoted_delimiters_newlines_and_doubled_quotes() {
        let events = decode(chunked_bytes(), &DecodeCfg::default()).expect("decode");
        assert_eq!(
            all_rows(&events),
            [
                vec!["a,b".to_owned(), "line1\nline2".to_owned()],
                vec!["say \"hi\"".to_owned(), "z".to_owned()],
            ]
        );
    }

    #[test]
    fn empty_input_yields_no_events() {
        let events = decode(Vec::new(), &DecodeCfg::default()).expect("decode");
        assert!(events.is_empty());
    }

    #[test]
    fn header_only_input_yields_one_header_only_chunk() {
        let events = decode(b"h1,h2\n".to_vec(), &DecodeCfg::default()).expect("decode");
        let chunk = *chunks(&events).first().expect("a chunk");
        assert_eq!(chunks(&events).len(), 1);
        assert!(chunk.is_first && chunk.is_last);
        assert!(chunk.rows.is_empty());
        assert_eq!(header_values(chunk), ["h1", "h2"]);
        chunk.validate().expect("valid chunk");
    }

    #[test]
    fn empty_cells_are_preserved() {
        let events = decode(b"a,b,c\n,,\n1,,3\n".to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(
            all_rows(&events),
            [
                vec![String::new(), String::new(), String::new()],
                vec!["1".to_owned(), String::new(), "3".to_owned()],
            ]
        );
    }

    #[test]
    fn ragged_short_rows_are_padded() {
        let events = decode(b"a,b,c\nx\ny,z\n".to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(
            all_rows(&events),
            [
                vec!["x".to_owned(), String::new(), String::new()],
                vec!["y".to_owned(), "z".to_owned(), String::new()],
            ]
        );
    }

    #[test]
    fn ragged_long_rows_fold_extras_into_the_last_cell() {
        let events =
            decode(b"a,b\nx,y,z,w\np,q\n".to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(
            all_rows(&events),
            [
                vec!["x".to_owned(), "y z w".to_owned()],
                vec!["p".to_owned(), "q".to_owned()],
            ]
        );
    }

    #[test]
    fn decodes_bom_utf8_utf16_and_windows_1251() {
        let text = "Привет, мир!";
        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend_from_slice(b"a,b\n");
        utf8.extend_from_slice(format!("\"{text}\"\n").as_bytes());
        let events = decode(utf8, &DecodeCfg::default()).expect("decode");
        assert_eq!(all_rows(&events)[0], vec![text.to_owned(), String::new()]);

        for (bom, little_endian) in [([0xFF, 0xFE], true), ([0xFE, 0xFF], false)] {
            let mut bytes = bom.to_vec();
            let plain = "Привет мир!";
            for unit in format!("{plain},{plain}\n{plain},{plain}\n").encode_utf16() {
                if little_endian {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                } else {
                    bytes.extend_from_slice(&unit.to_be_bytes());
                }
            }
            let events = decode(bytes, &DecodeCfg::default()).expect("decode");
            assert_eq!(
                all_rows(&events)[0],
                vec!["Привет мир!".to_owned(), "Привет мир!".to_owned()]
            );
        }

        let cyrillic = "Это пример русского текста в кодировке Windows-1251. \
                        Он содержит достаточно букв и слов, чтобы определить кодировку \
                        статистическим методом. Привет мир, как дела?"
            .repeat(4);
        let source_text = format!("\"{cyrillic}\",x\n\"{cyrillic}\",y\n");
        let (bytes, _, _) = encoding_rs::WINDOWS_1251.encode(&source_text);
        let events = decode(bytes.to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(all_rows(&events)[0], vec![cyrillic, "y".to_owned()]);
    }

    #[test]
    fn invalid_bytes_are_replaced_without_losing_text() {
        let cfg = DecodeCfg {
            encoding: EncodingChoice::Utf8,
            ..DecodeCfg::default()
        };
        let events = decode(b"a,b\n\xFFx,y\n".to_vec(), &cfg).expect("decode");
        assert_eq!(
            all_rows(&events)[0],
            vec!["\u{FFFD}x".to_owned(), "y".to_owned()]
        );
    }

    #[test]
    fn multiple_chunks_render_as_one_table() {
        let cfg = DecodeCfg {
            table_chunk_rows: 2,
            ..DecodeCfg::default()
        };
        let events = decode(b"h1,h2\na,b\nc,d\ne,f\n".to_vec(), &cfg).expect("decode");
        let chunks = chunks(&events);
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].is_first && !chunks[0].is_last);
        assert!(!chunks[1].is_first && chunks[1].is_last);
        for chunk in &chunks {
            assert_eq!(chunk.table_id, 0);
            assert_eq!(chunk.source, SourceKind::Native);
            assert_eq!(header_values(chunk), ["h1", "h2"]);
            assert_eq!(chunk.align, [Align::None, Align::None]);
            chunk.validate().expect("valid chunk");
        }

        let whole = vec![IrEvent::Block(Block::new(
            BlockKind::Table {
                header: vec![Span::Text("h1".into()), Span::Text("h2".into())],
                rows: vec![
                    vec![Span::Text("a".into()), Span::Text("b".into())],
                    vec![Span::Text("c".into()), Span::Text("d".into())],
                    vec![Span::Text("e".into()), Span::Text("f".into())],
                ],
                align: vec![Align::None, Align::None],
            },
            SourceKind::Native,
        ))];
        assert_eq!(render_events(events), render_events(whole));
        assert_eq!(
            String::from_utf8(render_events(vec![IrEvent::Block(Block::new(
                BlockKind::Table {
                    header: vec![Span::Text("h1".into()), Span::Text("h2".into())],
                    rows: vec![
                        vec![Span::Text("a".into()), Span::Text("b".into())],
                        vec![Span::Text("c".into()), Span::Text("d".into())],
                        vec![Span::Text("e".into()), Span::Text("f".into())],
                    ],
                    align: vec![Align::None, Align::None],
                },
                SourceKind::Native,
            ))]))
            .expect("utf8"),
            "| h1 | h2 |\n| --- | --- |\n| a | b |\n| c | d |\n| e | f |\n"
        );
    }

    #[test]
    fn byte_limit_also_produces_multiple_chunks() {
        let cfg = DecodeCfg {
            table_chunk_bytes: 3,
            ..DecodeCfg::default()
        };
        let events = decode(b"h1,h2\na,b\nc,d\ne,f\n".to_vec(), &cfg).expect("decode");
        let chunks = chunks(&events);
        assert!(chunks.len() >= 2);
        assert!(chunks.first().expect("first").is_first);
        assert!(chunks.last().expect("last").is_last);
        assert_eq!(all_rows(&events).len(), 3);
    }

    #[test]
    fn too_many_columns_is_a_format_error() {
        let header = vec!["x"; MAX_COLUMNS + 1].join(",");
        let bytes = format!("{header}\n1\n").into_bytes();
        match decode(bytes, &DecodeCfg::default()) {
            Err(DecodeError::Format(FormatError::TableLimit(_))) => {}
            other => panic!("expected a table-limit format error, got {other:?}"),
        }
    }

    #[test]
    fn reader_io_errors_are_mapped_to_decode_io_errors() {
        struct FailingRead;

        impl Read for FailingRead {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "read failed"))
            }
        }

        let source = ByteSource::from_reader(Box::new(FailingRead), 4096);
        let result = CsvDecoder::new()
            .decode(source, &DecodeCfg::default())
            .and_then(|stream| stream.collect::<Result<Vec<_>, _>>());
        assert!(matches!(result, Err(DecodeError::Io(_))), "{result:?}");
    }

    #[test]
    fn csv_parse_errors_are_mapped_to_format_errors() {
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .from_reader(&b"\xFF\n"[..]);
        let error = reader.headers().expect_err("invalid utf-8 record");
        assert!(matches!(
            map_csv_error_any(error),
            DecodeError::Format(FormatError::Invalid(_))
        ));
    }

    #[test]
    fn blank_lines_do_not_create_phantom_rows() {
        let events =
            decode(b"h1,h2\n\na,b\n\n\nc,d\n\n".to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(
            all_rows(&events),
            [
                vec!["a".to_owned(), "b".to_owned()],
                vec!["c".to_owned(), "d".to_owned()],
            ]
        );
    }

    #[test]
    fn normalizes_crlf_inside_quoted_cells() {
        let events =
            decode(b"a,b\n\"x\r\ny\",z\r\n".to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(
            all_rows(&events)[0],
            vec!["x\ny".to_owned(), "z".to_owned()]
        );
    }

    #[test]
    fn large_stream_keeps_chunks_bounded() {
        let cfg = DecodeCfg {
            table_chunk_rows: 100,
            table_chunk_bytes: 4096,
            ..DecodeCfg::default()
        };
        let mut bytes = b"h1,h2\n".to_vec();
        for _ in 0..50_000 {
            bytes.extend_from_slice(b"value,other\n");
        }
        let events = decode(bytes, &cfg).expect("decode");
        let chunks = chunks(&events);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.rows.len() <= 100);
            assert!(chunk.rows.iter().map(|row| row_bytes(row)).sum::<usize>() <= 4096 + 32);
        }
        assert_eq!(all_rows(&events).len(), 50_000);
        assert!(chunks.first().expect("first").is_first);
        assert!(chunks.last().expect("last").is_last);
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
    fn first_chunk_arrives_before_the_second_read() {
        let second_read = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&second_read);
        let mut first = b"h1,h2\n".to_vec();
        while first.len() < ENCODING_SAMPLE_MAX_BYTES + 64 {
            first.extend_from_slice(b"a,b\n");
        }
        let source = ByteSource::from_reader(
            Box::new(TwoStepRead {
                first,
                rest: b"last,last\n".to_vec(),
                second_read: flag,
            }),
            4096,
        );
        let cfg = DecodeCfg {
            encoding: EncodingChoice::Utf8,
            table_chunk_rows: 2,
            ..DecodeCfg::default()
        };
        let mut stream = CsvDecoder::new().decode(source, &cfg).expect("decode");
        let event = stream.next().expect("first event").expect("valid event");
        assert!(!second_read.load(Ordering::SeqCst));
        match event {
            IrEvent::TableChunk(chunk) => {
                assert!(chunk.is_first && !chunk.is_last);
                assert_eq!(chunk.rows.len(), 2);
            }
            other => panic!("expected a table chunk, got {other:?}"),
        }
    }

    #[test]
    fn file_source_decodes_mmap_and_empty_file() {
        let mut file = NamedTempFile::new().expect("temp file");
        file.write_all(b"h1,h2\na,b\n").expect("write");
        std::io::Write::flush(&mut file).expect("flush");
        let source = ByteSource::from_path(file.path(), 0).expect("from_path");
        let events = CsvDecoder::new()
            .decode(source, &DecodeCfg::default())
            .expect("decode")
            .collect::<Result<Vec<_>, _>>()
            .expect("events");
        assert_eq!(all_rows(&events), [vec!["a".to_owned(), "b".to_owned()]]);

        let empty = NamedTempFile::new().expect("temp file");
        let source = ByteSource::from_path(empty.path(), 0).expect("from_path");
        let events = CsvDecoder::new()
            .decode(source, &DecodeCfg::default())
            .expect("decode")
            .count();
        assert_eq!(events, 0);
    }

    #[test]
    fn sniff_matches_extension_and_content() {
        let decoder = CsvDecoder::new();
        assert!(decoder.sniff(b"a,b\nc,d\n", Some("txt")));
        assert!(decoder.sniff(b"a,b\nc,d\n", None));
        assert!(decoder.sniff(b"plain text", Some("csv")));
        assert!(!decoder.sniff(b"plain text", Some("txt")));
        assert!(!decoder.sniff(b"<html><body>x</body></html>", Some("csv")));
    }

    proptest! {
        #[test]
        fn cell_values_are_preserved(
            rows in prop::collection::vec(
                prop::collection::vec(
                    prop::collection::vec(
                        prop_oneof![
                            Just('a'), Just('b'), Just('ю'), Just('я'), Just('*'), Just('|'),
                            Just('#'), Just('_'), Just('\\'), Just('<'), Just('>'), Just('&'),
                            Just('🎉'), Just('😀'),
                        ],
                        1..8
                    ),
                    4..5
                ),
                1..6
            )
        ) {
            let mut bytes = b"h1,h2,h3,h4\n".to_vec();
            let expected: Vec<Vec<String>> = rows
                .iter()
                .map(|row| row.iter().map(|cell| cell.iter().collect()).collect())
                .collect();
            for row in &rows {
                let line = row
                    .iter()
                    .map(|cell| cell.iter().collect::<String>())
                    .collect::<Vec<_>>()
                    .join(",");
                bytes.extend_from_slice(line.as_bytes());
                bytes.push(b'\n');
            }
            let events = decode(bytes, &DecodeCfg::default()).expect("decode");
            let actual = all_rows(&events);
            for row in &expected {
                prop_assert!(actual.contains(row));
            }
            prop_assert_eq!(actual.len(), expected.len());
        }
    }
}
