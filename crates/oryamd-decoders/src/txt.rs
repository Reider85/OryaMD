//! Streaming plain-text decoder for the MVP reader and recovery scaffold.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Lines};

use oryamd_core::{
    recover_corrupt_block, Block, BlockKind, ByteSource, DecodeCfg, DecodeError, FileFormat,
    IoError, IrEvent, IrStream, SourceKind, Span, PARAGRAPH_MAX_BYTES,
};

use crate::detect::{classify_head, format_id};
use crate::encoding::{decode_to_utf8_with_warnings, resolve_encoding, ENCODING_SAMPLE_MAX_BYTES};

/// Decoder for plain text input.
///
/// This is the minimal streaming scaffold used to exercise the error and
/// logging contract of prompt 3.6. The full TXT heuristics arrive with E2-1
/// (prompt 4.1); this decoder only groups lines into paragraphs, never detects
/// structure and never buffers more than [`PARAGRAPH_MAX_BYTES`] per block.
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
        let paragraphs = ParagraphIter::new(BufReader::new(reader));
        Ok(Box::new(paragraphs.map(|block| block.map(IrEvent::Block))))
    }
}

/// Builds a raw paragraph block without interpreting its contents.
fn paragraph_block(text: String) -> Block {
    Block::new(
        BlockKind::Paragraph {
            spans: vec![Span::Text(text)],
        },
        SourceKind::Raw,
    )
}

/// Returns `true` for control characters that cannot be represented safely.
fn is_forbidden_control(character: char) -> bool {
    character.is_control() && !matches!(character, '\t' | '\n' | '\r')
}

/// Finds the largest UTF-8 boundary not exceeding `max_bytes`.
fn split_index(text: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end.max(1)
}

/// Lazily groups decoded lines into bounded paragraph blocks.
struct ParagraphIter<R: BufRead> {
    lines: Lines<R>,
    pending: VecDeque<String>,
    paragraph: String,
    finished: bool,
}

impl<R: BufRead> ParagraphIter<R> {
    fn new(reader: R) -> Self {
        Self {
            lines: reader.lines(),
            pending: VecDeque::new(),
            paragraph: String::new(),
            finished: false,
        }
    }
}

impl<R: BufRead> Iterator for ParagraphIter<R> {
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
                        return Some(Err(DecodeError::Io(IoError::from(error))));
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

            if line.len() > PARAGRAPH_MAX_BYTES {
                let cut = split_index(&line, PARAGRAPH_MAX_BYTES);
                let tail = line[cut..].to_string();
                let head = line[..cut].to_string();
                self.pending.push_front(tail);
                if self.paragraph.is_empty() {
                    return Some(Ok(paragraph_block(head)));
                }
                self.pending.push_front(head);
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
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use oryamd_core::EncodingChoice;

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
    fn empty_input_yields_no_events() {
        let events = decode(Vec::new(), &DecodeCfg::default()).expect("decode");
        assert!(events.is_empty());
    }

    struct TwoStepRead {
        first: Vec<u8>,
        rest: Vec<u8>,
        second_read: Arc<AtomicBool>,
    }

    impl Read for TwoStepRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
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
}
