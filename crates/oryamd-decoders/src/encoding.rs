//! Character-encoding detection and streaming UTF-8 decoding shared by the
//! TXT, CSV and HTML decoders.

use std::io::{self, Read};

use encoding_rs::{
    CoderResult, Decoder as RsDecoder, Encoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1251,
};
use oryamd_core::{DecodeError, EncodingChoice};

/// Maximum number of bytes used as a statistical encoding-detection sample.
pub const ENCODING_SAMPLE_MAX_BYTES: usize = 64 * 1024;

const IO_CHUNK_BYTES: usize = 8 * 1024;
const OUTPUT_CHUNK_BYTES: usize = 32 * 1024;

/// Aggregated report about malformed bytes encountered while decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodingWarning {
    /// Number of input chunks in which at least one byte was replaced.
    pub replacement_chunks: usize,
}

/// Resolves an [`EncodingChoice`] against an input sample.
///
/// A BOM wins over statistical detection. Unknown encodings are reported as
/// [`DecodeError::Format`] instead of being silently replaced.
pub fn resolve_encoding(
    choice: &EncodingChoice,
    sample: &[u8],
) -> Result<&'static Encoding, DecodeError> {
    let encoding = match choice {
        EncodingChoice::Auto => match bom_encoding(sample) {
            Some(encoding) => encoding,
            None => {
                let mut detector = chardetng::EncodingDetector::new();
                detector.feed(sample, false);
                detector.guess(None, true)
            }
        },
        EncodingChoice::Utf8 => UTF_8,
        EncodingChoice::Utf16Le => UTF_16LE,
        EncodingChoice::Utf16Be => UTF_16BE,
        EncodingChoice::Windows1251 => WINDOWS_1251,
    };
    if encoding == encoding_rs::REPLACEMENT || encoding == encoding_rs::X_USER_DEFINED {
        return Err(DecodeError::Format(oryamd_core::FormatError::Invalid(
            format!("unsupported encoding: {}", encoding.name()),
        )));
    }
    Ok(encoding)
}

/// Decodes a bounded byte sample into a string, stripping a leading BOM.
pub fn decode_sample(sample: &[u8], encoding: &'static Encoding) -> String {
    let (text, _) = encoding.decode_with_bom_removal(sample);
    text.into_owned()
}

/// Decodes a bounded sample with automatic encoding detection.
pub fn decode_sample_auto(sample: &[u8]) -> Option<String> {
    let encoding = resolve_encoding(&EncodingChoice::Auto, sample).ok()?;
    Some(decode_sample(sample, encoding))
}

/// Streaming decoder that converts an arbitrary byte reader into UTF-8.
///
/// The decoder keeps only bounded buffers and emits at most one warning from
/// `on_warning`, at end of input, with the aggregated replacement count.
pub struct DecodingReader<R, F>
where
    R: Read,
    F: FnMut(EncodingWarning) + Send,
{
    input: R,
    decoder: RsDecoder,
    input_buf: [u8; IO_CHUNK_BYTES],
    input_start: usize,
    input_end: usize,
    output_buf: Vec<u8>,
    output_start: usize,
    output_end: usize,
    input_exhausted: bool,
    decoder_finished: bool,
    finished: bool,
    replacement_chunks: usize,
    on_warning: F,
}

impl<R, F> DecodingReader<R, F>
where
    R: Read,
    F: FnMut(EncodingWarning) + Send,
{
    fn new(input: R, encoding: &'static Encoding, on_warning: F) -> Self {
        Self {
            input,
            decoder: encoding.new_decoder_with_bom_removal(),
            input_buf: [0u8; IO_CHUNK_BYTES],
            input_start: 0,
            input_end: 0,
            output_buf: vec![0u8; OUTPUT_CHUNK_BYTES],
            output_start: 0,
            output_end: 0,
            input_exhausted: false,
            decoder_finished: false,
            finished: false,
            replacement_chunks: 0,
            on_warning,
        }
    }

    fn drain_output(&mut self, target: &mut [u8]) -> usize {
        let count = target.len().min(self.output_end - self.output_start);
        target[..count]
            .copy_from_slice(&self.output_buf[self.output_start..self.output_start + count]);
        self.output_start += count;
        count
    }

    fn compact_input(&mut self) {
        if self.input_start > 0 {
            self.input_buf
                .copy_within(self.input_start..self.input_end, 0);
            self.input_end -= self.input_start;
            self.input_start = 0;
        }
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.replacement_chunks > 0 {
            (self.on_warning)(EncodingWarning {
                replacement_chunks: self.replacement_chunks,
            });
        }
    }
}

impl<R, F> Read for DecodingReader<R, F>
where
    R: Read,
    F: FnMut(EncodingWarning) + Send,
{
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        if target.is_empty() || self.finished {
            return Ok(0);
        }
        if self.output_start < self.output_end {
            return Ok(self.drain_output(target));
        }

        loop {
            self.compact_input();
            if !self.input_exhausted && self.input_end < self.input_buf.len() {
                let count = self.input.read(&mut self.input_buf[self.input_end..])?;
                if count == 0 {
                    self.input_exhausted = true;
                } else {
                    self.input_end += count;
                }
            }

            let (result, read, written, had_errors) = if self.decoder_finished {
                (CoderResult::InputEmpty, 0, 0, false)
            } else {
                let outcome = self.decoder.decode_to_utf8(
                    &self.input_buf[..self.input_end],
                    &mut self.output_buf,
                    self.input_exhausted,
                );
                if self.input_exhausted && outcome.0 == CoderResult::InputEmpty {
                    self.decoder_finished = true;
                }
                outcome
            };
            self.input_start += read;
            self.output_start = 0;
            self.output_end = written;
            if had_errors {
                self.replacement_chunks += 1;
            }

            if self.output_end > 0 {
                return Ok(self.drain_output(target));
            }
            if result == CoderResult::InputEmpty && self.input_exhausted {
                self.finish();
                return Ok(0);
            }
        }
    }
}

/// Builds a streaming UTF-8 decoder with a caller-provided warning handler.
pub fn decode_to_utf8<R, F>(
    reader: R,
    encoding: &'static Encoding,
    on_warning: F,
) -> DecodingReader<R, F>
where
    R: Read,
    F: FnMut(EncodingWarning) + Send,
{
    DecodingReader::new(reader, encoding, on_warning)
}

/// Builds a streaming UTF-8 decoder that reports replacements via `tracing`.
pub fn decode_to_utf8_with_warnings<R>(reader: R, encoding: &'static Encoding) -> impl Read + Send
where
    R: Read + Send,
{
    decode_to_utf8(reader, encoding, |warning| {
        tracing::warn!(
            replacement_chunks = warning.replacement_chunks,
            "malformed bytes were replaced with U+FFFD"
        );
    })
}

/// Returns the encoding declared by a leading BOM, if one is present.
pub fn bom_encoding(sample: &[u8]) -> Option<&'static Encoding> {
    if sample.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Some(UTF_8)
    } else if sample.starts_with(&[0xFF, 0xFE]) {
        Some(UTF_16LE)
    } else if sample.starts_with(&[0xFE, 0xFF]) {
        Some(UTF_16BE)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use super::*;

    struct ByteAtATime {
        bytes: Vec<u8>,
        pos: usize,
    }

    impl ByteAtATime {
        fn new(bytes: &[u8]) -> Self {
            Self {
                bytes: bytes.to_vec(),
                pos: 0,
            }
        }
    }

    impl Read for ByteAtATime {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.pos == self.bytes.len() {
                return Ok(0);
            }
            buf[0] = self.bytes[self.pos];
            self.pos += 1;
            Ok(1)
        }
    }

    #[test]
    fn boms_take_precedence_over_statistical_detection() {
        assert_eq!(
            resolve_encoding(&EncodingChoice::Auto, &[0xEF, 0xBB, 0xBF]).unwrap(),
            UTF_8
        );
        assert_eq!(
            resolve_encoding(&EncodingChoice::Auto, &[0xFF, 0xFE, b'a', 0]).unwrap(),
            UTF_16LE
        );
        assert_eq!(
            resolve_encoding(&EncodingChoice::Auto, &[0xFE, 0xFF, 0, b'a']).unwrap(),
            UTF_16BE
        );
    }

    #[test]
    fn sample_decoding_strips_boms_for_signatures() {
        use crate::detect::is_html_signature;

        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend_from_slice("<h1>Привет</h1>".as_bytes());
        assert_eq!(decode_sample(&utf8, UTF_8), "<h1>Привет</h1>");
        assert_eq!(
            decode_sample_auto(&utf8).as_deref(),
            Some("<h1>Привет</h1>")
        );
        assert!(is_html_signature(&decode_sample_auto(&utf8).expect("utf8")));

        for (bom, encoding, little_endian) in [
            ([0xFF, 0xFE], UTF_16LE, true),
            ([0xFE, 0xFF], UTF_16BE, false),
        ] {
            let mut bytes = bom.to_vec();
            for unit in "<h1>Привет</h1>".encode_utf16() {
                if little_endian {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                } else {
                    bytes.extend_from_slice(&unit.to_be_bytes());
                }
            }
            assert_eq!(decode_sample(&bytes, encoding), "<h1>Привет</h1>");
            assert_eq!(
                decode_sample_auto(&bytes).as_deref(),
                Some("<h1>Привет</h1>")
            );
            assert!(is_html_signature(
                &decode_sample_auto(&bytes).expect("utf16")
            ));
        }
    }

    #[test]
    fn explicit_choices_are_honoured() {
        assert_eq!(
            resolve_encoding(&EncodingChoice::Utf8, b"x").unwrap(),
            UTF_8
        );
        assert_eq!(
            resolve_encoding(&EncodingChoice::Utf16Le, b"x").unwrap(),
            UTF_16LE
        );
        assert_eq!(
            resolve_encoding(&EncodingChoice::Utf16Be, b"x").unwrap(),
            UTF_16BE
        );
        assert_eq!(
            resolve_encoding(&EncodingChoice::Windows1251, b"x").unwrap(),
            WINDOWS_1251
        );
    }

    #[test]
    fn streaming_decode_splits_multibyte_characters() {
        let bytes = "Привет, мир!".as_bytes().to_vec();
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let mut decoder = decode_to_utf8(ByteAtATime::new(&bytes), UTF_8, move |warning| {
            sink.lock().expect("lock").push(warning);
        });
        let mut output = String::new();
        decoder.read_to_string(&mut output).expect("decode");
        assert_eq!(output, "Привет, мир!");
        assert!(warnings.lock().expect("lock").is_empty());
    }

    #[test]
    fn trailing_incomplete_sequence_does_not_reuse_a_finished_decoder() {
        let mut decoder = decode_to_utf8(Cursor::new(vec![0xC2]), UTF_8, |_| {});
        let mut byte = [0u8; 1];
        let mut output = Vec::new();
        loop {
            let count = decoder.read(&mut byte).expect("read");
            if count == 0 {
                break;
            }
            output.push(byte[0]);
        }
        assert_eq!(String::from_utf8(output).expect("utf8"), "\u{FFFD}");
    }

    #[test]
    fn bom_is_removed_by_the_decoder() {
        let bytes = [0xEF, 0xBB, 0xBF, b'h', b'i'];
        let mut output = String::new();
        decode_to_utf8(Cursor::new(bytes), UTF_8, |_| {})
            .read_to_string(&mut output)
            .expect("decode");
        assert_eq!(output, "hi");
    }

    #[test]
    fn invalid_bytes_produce_one_aggregated_warning() {
        let bytes = [0x66, 0xFF, 0x80, 0x67];
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let mut output = String::new();
        decode_to_utf8(Cursor::new(bytes), UTF_8, move |warning| {
            sink.lock().expect("lock").push(warning);
        })
        .read_to_string(&mut output)
        .expect("decode");
        assert_eq!(output, "f\u{FFFD}\u{FFFD}g");
        let warnings = warnings.lock().expect("lock");
        assert_eq!(warnings.len(), 1, "warnings must be aggregated");
        assert!(warnings[0].replacement_chunks >= 1);
    }

    #[test]
    fn windows_1251_is_detected_and_decoded() {
        let text = "Это пример русского текста в кодировке Windows-1251. \
                    Он содержит достаточно букв и слов, чтобы определить кодировку \
                    статистическим методом. Привет мир, как дела? \
                    Это тестовый документ с кириллицей и пробелами между словами."
            .repeat(4);
        let (bytes, _, _) = WINDOWS_1251.encode(&text);
        let sample = &bytes[..bytes.len().min(ENCODING_SAMPLE_MAX_BYTES)];
        let encoding = resolve_encoding(&EncodingChoice::Auto, sample).expect("encoding");
        let decoded = decode_sample(&bytes, encoding);
        assert_eq!(decoded, text);
    }
}
