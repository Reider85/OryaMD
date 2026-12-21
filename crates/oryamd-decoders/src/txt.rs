//! Streaming plain-text decoder for the MVP (E2-1).

use std::collections::VecDeque;
use std::io::Read;

use memchr::memchr2;

use oryamd_core::{
    recover_corrupt_block, Block, BlockKind, ByteSource, DecodeCfg, DecodeError, FileFormat,
    IoError, IrEvent, IrStream, SourceKind, Span, PARAGRAPH_MAX_BYTES,
};

use crate::detect::{classify_head, format_id};
use crate::encoding::{decode_to_utf8_with_warnings, resolve_encoding, ENCODING_SAMPLE_MAX_BYTES};

const CHUNK_BYTES: usize = 8 * 1024;

/// Decoder for plain text input.
///
/// Groups decoded lines into bounded [`BlockKind::Paragraph`] blocks tagged with
/// [`SourceKind::Raw`]. Header, list and table detection belongs to `oryamd-detect`.
pub struct TxtDecoder;

impl TxtDecoder {
    /// Creates a TXT decoder.
    pub fn new() -> Self {
        Self
    }
}

impl Default for TxtDecoder {
    fn default() -> Self {
        Self
    }
}

impl crate::Decoder for TxtDecoder {
    fn id(&self) -> &'static str {
        format_id(FileFormat::Txt)
    }

    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool {
        classify_head(head, ext).is_ok_and(|format| format == FileFormat::Txt)
    }

    fn decode(&self, mut src: ByteSource, cfg: &DecodeCfg) -> Result<IrStream, DecodeError> {
        let sample = src.read_head(ENCODING_SAMPLE_MAX_BYTES)?;
        let encoding = resolve_encoding(&cfg.encoding, &sample)?;
        let reader = decode_to_utf8_with_warnings(src, encoding);
        let paragraphs = ParagraphIter::new(reader);
        Ok(Box::new(paragraphs.map(|block| block.map(IrEvent::Block))))
    }
}

fn paragraph_block(text: String) -> Block {
    Block::new(
        BlockKind::Paragraph {
            spans: vec![Span::Text(text)],
        },
        SourceKind::Raw,
    )
}

fn is_forbidden_control(character: char) -> bool {
    character.is_control() && !matches!(character, '\t' | '\n' | '\r')
}

fn take_line(line: &mut Vec<u8>) -> String {
    let bytes = std::mem::take(line);
    match std::str::from_utf8(&bytes) {
        Ok(text) => text.to_owned(),
        Err(error) => {
            let valid = error.valid_up_to();
            if error.error_len().is_some() {
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                let text = String::from_utf8_lossy(&bytes[..valid]).into_owned();
                line.extend_from_slice(&bytes[valid..]);
                text
            }
        }
    }
}

fn take_prefix(line: &mut Vec<u8>, cut: usize) -> String {
    let tail = line.split_off(cut);
    let text = String::from_utf8_lossy(line).into_owned();
    *line = tail;
    text
}

fn split_index(bytes: &[u8], max_bytes: usize) -> usize {
    let mut end = max_bytes.min(bytes.len());
    while end > 0 && bytes.get(end).is_some_and(|byte| byte & 0xC0 == 0x80) {
        end -= 1;
    }
    end.max(1).min(bytes.len())
}

struct LineReader<R: Read> {
    input: R,
    chunk: [u8; CHUNK_BYTES],
    chunk_start: usize,
    chunk_end: usize,
    line: Vec<u8>,
    pending_lf: bool,
    finished: bool,
}

impl<R: Read> LineReader<R> {
    fn new(input: R) -> Self {
        Self {
            input,
            chunk: [0u8; CHUNK_BYTES],
            chunk_start: 0,
            chunk_end: 0,
            line: Vec::new(),
            pending_lf: false,
            finished: false,
        }
    }
}

impl<R: Read> Iterator for LineReader<R> {
    type Item = Result<String, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished && self.line.is_empty() {
            return None;
        }
        loop {
            if self.chunk_start == self.chunk_end {
                match self.input.read(&mut self.chunk) {
                    Ok(0) => {
                        self.finished = true;
                        if self.line.is_empty() {
                            return None;
                        }
                        let text = String::from_utf8_lossy(&self.line).into_owned();
                        self.line.clear();
                        return Some(Ok(text));
                    }
                    Ok(count) => {
                        self.chunk_start = 0;
                        self.chunk_end = count;
                    }
                    Err(error) => {
                        self.finished = true;
                        return Some(Err(DecodeError::Io(IoError::from(error))));
                    }
                }
            }
            if self.pending_lf {
                self.pending_lf = false;
                if self.chunk[self.chunk_start] == b'\n' {
                    self.chunk_start += 1;
                    if self.chunk_start == self.chunk_end {
                        continue;
                    }
                }
            }
            let available = &self.chunk[self.chunk_start..self.chunk_end];
            if let Some(position) = memchr2(b'\n', b'\r', available) {
                let terminator = available[position];
                self.line.extend_from_slice(&available[..position]);
                self.chunk_start += position + 1;
                if terminator == b'\r' {
                    if self.chunk_start < self.chunk_end {
                        if self.chunk[self.chunk_start] == b'\n' {
                            self.chunk_start += 1;
                        }
                    } else {
                        self.pending_lf = true;
                    }
                }
                return Some(Ok(take_line(&mut self.line)));
            }
            self.line.extend_from_slice(available);
            self.chunk_start = self.chunk_end;
            if self.line.len() >= PARAGRAPH_MAX_BYTES {
                let cut = split_index(&self.line, PARAGRAPH_MAX_BYTES);
                if cut < self.line.len() {
                    return Some(Ok(take_prefix(&mut self.line, cut)));
                }
            }
        }
    }
}

struct ParagraphIter<R: Read> {
    lines: LineReader<R>,
    pending: VecDeque<String>,
    paragraph: String,
    finished: bool,
}

impl<R: Read> ParagraphIter<R> {
    fn new(reader: R) -> Self {
        Self {
            lines: LineReader::new(reader),
            pending: VecDeque::new(),
            paragraph: String::new(),
            finished: false,
        }
    }
}

impl<R: Read> Iterator for ParagraphIter<R> {
    type Item = Result<Block, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        loop {
            let line = if let Some(line) = self.pending.pop_front() {
                line
            } else {
                match self.lines.next() {
                    Some(Ok(line)) => line,
                    Some(Err(error)) => {
                        self.finished = true;
                        return Some(Err(error));
                    }
                    None => {
                        self.finished = true;
                        return (!self.paragraph.is_empty())
                            .then(|| Ok(paragraph_block(std::mem::take(&mut self.paragraph))));
                    }
                }
            };

            if line.chars().all(char::is_whitespace) {
                if self.paragraph.is_empty() {
                    continue;
                }
                return Some(Ok(paragraph_block(std::mem::take(&mut self.paragraph))));
            }

            if line.chars().any(is_forbidden_control) {
                if self.paragraph.is_empty() {
                    return Some(Ok(recover_corrupt_block(line, "control_characters", None)));
                }
                self.pending.push_front(line);
                return Some(Ok(paragraph_block(std::mem::take(&mut self.paragraph))));
            }

            let separator = usize::from(!self.paragraph.is_empty());
            if self.paragraph.len() + separator + line.len() > PARAGRAPH_MAX_BYTES {
                self.pending.push_front(line);
                return Some(Ok(paragraph_block(std::mem::take(&mut self.paragraph))));
            }
            if separator == 1 {
                self.paragraph.push('\n');
            }
            self.paragraph.push_str(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use oryamd_core::EncodingChoice;
    use proptest::prelude::*;
    use tempfile::NamedTempFile;

    use super::*;
    use crate::Decoder;

    fn decode(bytes: Vec<u8>, cfg: &DecodeCfg) -> Result<Vec<IrEvent>, DecodeError> {
        TxtDecoder
            .decode(ByteSource::from_cursor(bytes), cfg)
            .and_then(|stream| stream.collect())
    }

    fn paragraph_text(event: &IrEvent) -> &str {
        match event {
            IrEvent::Block(Block {
                kind: BlockKind::Paragraph { spans },
                ..
            }) => match spans.as_slice() {
                [Span::Text(text)] => text,
                other => panic!("unexpected spans: {other:?}"),
            },
            other => panic!("expected a paragraph, got {other:?}"),
        }
    }

    fn event_text(event: &IrEvent) -> String {
        match event {
            IrEvent::Block(block) => match &block.kind {
                BlockKind::Paragraph { spans } => spans
                    .iter()
                    .filter_map(|span| match span {
                        Span::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect(),
                BlockKind::Unknown { raw, .. } => raw.clone(),
                _ => String::new(),
            },
            IrEvent::TableChunk(_) => String::new(),
        }
    }

    #[test]
    fn groups_lines_into_paragraphs() {
        let events = decode(
            b"first line\nsecond line\n\nthird\n".to_vec(),
            &DecodeCfg::default(),
        )
        .expect("decode");
        assert_eq!(events.len(), 2);
        assert_eq!(paragraph_text(&events[0]), "first line\nsecond line");
        assert_eq!(paragraph_text(&events[1]), "third");
    }

    #[test]
    fn normalizes_crlf_and_strips_bom() {
        let bytes = b"\xEF\xBB\xBFa\r\nb\r\n".to_vec();
        let events = decode(bytes, &DecodeCfg::default()).expect("decode");
        assert_eq!(events.len(), 1);
        assert_eq!(paragraph_text(&events[0]), "a\nb");
    }

    #[test]
    fn normalizes_lone_carriage_returns() {
        let events = decode(b"a\rb\r\rc\n".to_vec(), &DecodeCfg::default()).expect("decode");
        let texts: Vec<_> = events.iter().map(paragraph_text).collect();
        assert_eq!(texts, ["a\nb", "c"]);

        let events = decode(b"a\rb\n".to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(events.len(), 1);
        assert_eq!(paragraph_text(&events[0]), "a\nb");
    }

    #[test]
    fn decodes_explicit_encodings() {
        let text = "Привет";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let cfg = DecodeCfg {
            encoding: EncodingChoice::Utf16Le,
            ..DecodeCfg::default()
        };
        let events = decode(bytes, &cfg).expect("decode");
        assert_eq!(paragraph_text(&events[0]), text);

        let (bytes, _, _) = encoding_rs::WINDOWS_1251.encode(text);
        let cfg = DecodeCfg {
            encoding: EncodingChoice::Windows1251,
            ..DecodeCfg::default()
        };
        let events = decode(bytes.to_vec(), &cfg).expect("decode");
        assert_eq!(paragraph_text(&events[0]), text);
    }

    #[test]
    fn decodes_utf16_with_bom() {
        let text = "Привет, мир!";
        for (bom, little_endian) in [([0xFF, 0xFE], true), ([0xFE, 0xFF], false)] {
            let mut bytes = bom.to_vec();
            for unit in text.encode_utf16() {
                if little_endian {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                } else {
                    bytes.extend_from_slice(&unit.to_be_bytes());
                }
            }
            let events = decode(bytes, &DecodeCfg::default()).expect("decode");
            assert_eq!(paragraph_text(&events[0]), text);
        }
    }

    #[test]
    fn windows_1251_without_bom_is_auto_detected() {
        let text = "Это пример русского текста в кодировке Windows-1251. \
                    Он содержит достаточно букв и слов, чтобы определить кодировку \
                    статистическим методом. Привет мир, как дела?"
            .repeat(4);
        let (bytes, _, _) = encoding_rs::WINDOWS_1251.encode(&text);
        let events = decode(bytes.to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(paragraph_text(&events[0]), text);
    }

    #[test]
    fn invalid_bytes_are_replaced_without_losing_text() {
        let cfg = DecodeCfg {
            encoding: EncodingChoice::Utf8,
            ..DecodeCfg::default()
        };
        let events = decode(b"a\xFFb\n".to_vec(), &cfg).expect("decode");
        assert_eq!(paragraph_text(&events[0]), "a\u{FFFD}b");
    }

    #[test]
    fn control_characters_become_unknown_blocks() {
        let events = decode(b"a\0b\n".to_vec(), &DecodeCfg::default()).expect("decode");
        assert_eq!(events.len(), 1);
        match &events[0] {
            IrEvent::Block(Block {
                kind: BlockKind::Unknown { raw, .. },
                ..
            }) => assert_eq!(raw, "a\0b"),
            other => panic!("expected an Unknown block, got {other:?}"),
        }
    }

    #[test]
    fn oversized_lines_are_split_on_char_boundaries() {
        let text = "ю".repeat(PARAGRAPH_MAX_BYTES / 2 + 3);
        let events = decode(text.as_bytes().to_vec(), &DecodeCfg::default()).expect("decode");
        assert!(events.len() >= 2);
        let restored: String = events.iter().map(paragraph_text).collect();
        assert_eq!(restored, text);
    }

    #[test]
    fn oversized_multiline_paragraph_splits_at_line_boundary() {
        let line = "a".repeat(1024);
        let text = line.repeat(PARAGRAPH_MAX_BYTES / 1024 + 4);
        let events = decode(text.as_bytes().to_vec(), &DecodeCfg::default()).expect("decode");
        assert!(events.len() >= 2);
        for event in &events {
            assert!(paragraph_text(event).len() <= PARAGRAPH_MAX_BYTES);
        }
        let restored: String = events.iter().map(paragraph_text).collect();
        assert_eq!(restored.replace('\n', ""), text.replace('\n', ""));
    }

    #[test]
    fn empty_input_yields_no_events() {
        let events = decode(Vec::new(), &DecodeCfg::default()).expect("decode");
        assert!(events.is_empty());
    }

    #[test]
    fn whitespace_only_input_yields_no_events() {
        let events = decode(b"   \t \n\n \r\n ".to_vec(), &DecodeCfg::default()).expect("decode");
        assert!(events.is_empty());
    }

    #[test]
    fn sniff_matches_extension_and_content() {
        let decoder = TxtDecoder::new();
        assert!(decoder.sniff(b"plain text", Some("txt")));
        assert!(decoder.sniff(b"plain text", None));
        assert!(!decoder.sniff(b"plain text", Some("csv")));
        assert!(!decoder.sniff(b"plain text", Some("html")));
        assert!(!decoder.sniff(b"a,b\nc,d\n", None));
        assert!(!decoder.sniff(b"<html><body>x</body></html>", Some("txt")));
        assert!(!decoder.sniff(b"a\0b", Some("txt")));

        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(b"plain text");
        assert!(decoder.sniff(&utf8_bom, Some("txt")));

        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend("Привет".encode_utf16().flat_map(u16::to_le_bytes));
        assert!(decoder.sniff(&utf16, Some("txt")));
    }

    #[test]
    fn file_source_decodes_mmap_and_empty_file() {
        let mut file = NamedTempFile::new().expect("temp file");
        file.write_all(b"first\n\nsecond\n").expect("write");
        file.flush().expect("flush");
        let source = ByteSource::from_path(file.path(), 0).expect("from_path");
        let events = TxtDecoder
            .decode(source, &DecodeCfg::default())
            .expect("decode")
            .collect::<Result<Vec<_>, _>>()
            .expect("events");
        assert_eq!(events.len(), 2);
        assert_eq!(paragraph_text(&events[0]), "first");
        assert_eq!(paragraph_text(&events[1]), "second");

        let empty = NamedTempFile::new().expect("temp file");
        let source = ByteSource::from_path(empty.path(), 0).expect("from_path");
        let events = TxtDecoder
            .decode(source, &DecodeCfg::default())
            .expect("decode")
            .collect::<Result<Vec<_>, _>>()
            .expect("events");
        assert!(events.is_empty());
    }

    struct TwoStepRead {
        first: Vec<u8>,
        rest: Vec<u8>,
        second_read: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl Read for TwoStepRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let source = if self.first.is_empty() {
                self.second_read
                    .store(true, std::sync::atomic::Ordering::SeqCst);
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
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let second_read = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&second_read);
        let mut first = b"first\n\n".to_vec();
        first.extend_from_slice(&vec![b' '; ENCODING_SAMPLE_MAX_BYTES]);
        let reader = TwoStepRead {
            first,
            rest: b"second\n".to_vec(),
            second_read: flag,
        };
        let source = ByteSource::from_reader(Box::new(reader), 4096);
        let mut stream = TxtDecoder
            .decode(source, &DecodeCfg::default())
            .expect("decode");
        let event = stream.next().expect("first event").expect("valid event");
        assert!(!second_read.load(Ordering::SeqCst));
        assert_eq!(paragraph_text(&event), "first");
    }

    proptest! {
        #[test]
        fn source_to_ir_preserves_non_whitespace_characters(
            lines in prop::collection::vec(
                prop::collection::vec(
                    prop_oneof![
                        Just('a'), Just('b'), Just('ю'), Just('я'), Just('*'), Just('|'),
                        Just('#'), Just('_'), Just('\\'), Just('<'), Just('>'), Just('&'),
                        Just('🎉'), Just('😀'),
                    ],
                    1..24
                ),
                0..12
            )
        ) {
            let mut text = String::new();
            for (index, line) in lines.iter().enumerate() {
                if index > 0 {
                    text.push_str(if index % 3 == 0 { "\n\n" } else { "\n" });
                }
                text.extend(line.iter().copied());
            }
            let events = decode(text.as_bytes().to_vec(), &DecodeCfg::default()).expect("decode");
            let expected: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
            let actual: String = events.iter().map(event_text).collect::<String>()
                .chars().filter(|ch| !ch.is_whitespace()).collect();
            prop_assert_eq!(actual, expected);
        }
    }
}
