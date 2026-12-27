//! Content signatures and extension-based format detection.

use std::path::Path;

use oryamd_core::{DecodeError, FileFormat, Unsupported};

use crate::encoding::{bom_encoding, decode_sample_auto};

const HTML_TAGS: [&str; 13] = [
    "h1", "h2", "h3", "h4", "h5", "h6", "table", "ul", "ol", "pre", "p", "head", "body",
];

/// Returns `true` when the head looks like binary data rather than text.
///
/// A NUL byte is always binary; otherwise more than 10% of C0 control bytes
/// (excluding tab, LF, CR and form feed) marks the input as binary.
pub fn is_binary(head: &[u8]) -> bool {
    if head.is_empty() {
        return false;
    }
    let mut controls = 0usize;
    for &byte in head {
        if byte == 0 {
            return true;
        }
        if byte < 0x20 && !matches!(byte, b'\t' | b'\n' | b'\r' | 0x0C) {
            controls += 1;
        }
    }
    controls > head.len() / 10
}

/// Checks leading HTML markup (doctype, `<html>` or a structural tag).
pub fn is_html_signature(text: &str) -> bool {
    let trimmed = text.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{feff}');
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        return true;
    }
    let Some(rest) = lower.strip_prefix('<') else {
        return false;
    };
    HTML_TAGS.iter().any(|tag| {
        rest.strip_prefix(tag).is_some_and(|after| {
            after.starts_with('>') || after.starts_with(|c: char| c.is_ascii_whitespace())
        })
    })
}

/// Detects the most likely CSV delimiter from a head sample.
///
/// Candidates are tried in the fixed order `,`, `;`, `\t`. A candidate needs at
/// least two non-empty records with the same field count of at least two.
/// Quoted delimiters and doubled quotes are handled; malformed quoting rejects
/// the candidate.
pub fn sniff_delimiter(head: &[u8]) -> Option<u8> {
    'candidates: for delimiter in *b",;\t" {
        let mut expected: Option<usize> = None;
        let mut records = 0usize;
        let has_partial_tail = !head.ends_with(b"\n");
        let total = head.iter().filter(|&&byte| byte == b'\n').count() + 1;
        for (index, raw) in head.split(|&byte| byte == b'\n').enumerate() {
            let line = raw.strip_suffix(b"\r").unwrap_or(raw);
            if !line.iter().any(|byte| !byte.is_ascii_whitespace()) {
                continue;
            }
            let partial_tail = has_partial_tail && index + 1 == total;
            let Some(fields) = count_fields(line, delimiter) else {
                if partial_tail {
                    break;
                }
                continue 'candidates;
            };
            if fields < 2 || expected.is_some_and(|seen| seen != fields) {
                if partial_tail {
                    break;
                }
                continue 'candidates;
            }
            expected = Some(fields);
            records += 1;
        }
        if records >= 2 {
            return Some(delimiter);
        }
    }
    None
}

/// Classifies a head sample using content signatures, then the extension.
///
/// Content wins when it contradicts the extension. Signatures are checked on
/// ASCII-compatible bytes without requiring valid UTF-8: HTML tags and CSV
/// delimiters are ASCII, so Windows-1251 HTML/CSV without a BOM is detected by
/// content even with a wrong extension. A leading BOM selects UTF-8/UTF-16
/// decoding (with BOM removal) before signature checks. Binary payloads are
/// rejected both with and without a BOM: NUL or more than 10% C0 control bytes
/// in the raw or decoded text, or more than 10% U+FFFD replacement characters
/// in a BOM-decoded head.
///
/// Empty input has no signatures and follows the extension: `.txt` or no
/// extension yields [`FileFormat::Txt`], `.csv` yields [`FileFormat::Csv`],
/// `.html`/`.htm` yields [`FileFormat::Html`], and any other extension is
/// unsupported.
pub fn classify_head(head: &[u8], ext: Option<&str>) -> Result<FileFormat, DecodeError> {
    let ext = ext.map(|value| value.to_ascii_lowercase());
    let (signature, format) = if bom_encoding(head).is_some() {
        let Some(text) = decode_sample_auto(head) else {
            return Err(unsupported("BOM head could not be decoded"));
        };
        if is_binary(text.as_bytes())
            || excessive_replacements(&text)
            || (head.starts_with(&[0xEF, 0xBB, 0xBF]) && is_binary(&head[3..]))
        {
            tracing::debug!(
                target: "oryamd_decoders::detect",
                "binary BOM head rejected"
            );
            return Err(unsupported("binary input with a text BOM"));
        }
        let format = classify_signature(&text, text.as_bytes(), ext.as_deref())?;
        (text, format)
    } else {
        if is_binary(head) {
            tracing::debug!(
                target: "oryamd_decoders::detect",
                "binary head rejected without a text BOM"
            );
            return Err(unsupported("binary input without a text BOM"));
        }
        // ASCII (< 0x80) is never a UTF-8 continuation byte, so lossy decoding
        // preserves every HTML tag and CSV delimiter even in non-UTF-8 text.
        let text = String::from_utf8_lossy(head);
        let format = classify_signature(&text, head, ext.as_deref())?;
        (text.into_owned(), format)
    };
    tracing::debug!(
        target: "oryamd_decoders::detect",
        extension = ext.as_deref().unwrap_or("<none>"),
        head = oryamd_core::bounded_fragment(&signature, 200),
        format = format_id(format),
        "format detected"
    );
    Ok(format)
}

fn classify_signature(
    text: &str,
    delimiter_bytes: &[u8],
    ext: Option<&str>,
) -> Result<FileFormat, DecodeError> {
    if is_html_signature(text) {
        return Ok(FileFormat::Html);
    }
    if sniff_delimiter(delimiter_bytes).is_some() {
        return Ok(FileFormat::Csv);
    }
    match ext {
        Some("csv") => Ok(FileFormat::Csv),
        Some("html" | "htm") => Ok(FileFormat::Html),
        Some("txt") | None => Ok(FileFormat::Txt),
        Some(other) => Err(unsupported(format!("unknown extension: {other}"))),
    }
}

/// Returns `true` when more than 10% of decoded characters are U+FFFD.
fn excessive_replacements(text: &str) -> bool {
    let total = text.chars().count();
    total > 0 && text.chars().filter(|&ch| ch == '\u{FFFD}').count() * 10 > total
}

/// Stable decoder id associated with a detected format.
pub fn format_id(format: FileFormat) -> &'static str {
    match format {
        FileFormat::Txt => "txt",
        FileFormat::Csv => "csv",
        FileFormat::Html => "html",
    }
}

/// Detects the input format and verifies that a matching decoder is registered.
pub fn detect_format(
    registry: &[Box<dyn crate::Decoder>],
    path: Option<&Path>,
    head: &[u8],
) -> Result<FileFormat, DecodeError> {
    let ext = path
        .and_then(Path::extension)
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase());
    let format = classify_head(head, ext.as_deref())?;
    let id = format_id(format);
    if registry.iter().any(|decoder| decoder.id() == id) {
        Ok(format)
    } else {
        Err(unsupported(format!(
            "no decoder registered for detected format {id}"
        )))
    }
}

fn unsupported(message: impl Into<String>) -> DecodeError {
    DecodeError::Unsupported(Unsupported::Format(message.into()))
}

fn count_fields(line: &[u8], delimiter: u8) -> Option<usize> {
    let mut fields = 1usize;
    let mut quoted = false;
    let mut index = 0usize;
    while index < line.len() {
        match line[index] {
            b'"' if quoted && line.get(index + 1) == Some(&b'"') => index += 2,
            b'"' => {
                quoted = !quoted;
                index += 1;
            }
            byte if byte == delimiter && !quoted => {
                fields += 1;
                index += 1;
            }
            _ => index += 1,
        }
    }
    if quoted {
        None
    } else {
        Some(fields)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use oryamd_core::{render, ByteSource, DecodeCfg};

    use super::*;
    use crate::DecoderRegistry;

    fn cp1251(text: &str) -> Vec<u8> {
        encoding_rs::WINDOWS_1251.encode(text).0.into_owned()
    }

    fn utf16_with_bom(text: &str, little_endian: bool) -> Vec<u8> {
        let mut bytes = if little_endian {
            vec![0xFF, 0xFE]
        } else {
            vec![0xFE, 0xFF]
        };
        for unit in text.encode_utf16() {
            if little_endian {
                bytes.extend_from_slice(&unit.to_le_bytes());
            } else {
                bytes.extend_from_slice(&unit.to_be_bytes());
            }
        }
        bytes
    }

    fn russian_text() -> String {
        "Это пример русского текста в кодировке Windows-1251. \
         Он содержит достаточно букв и слов, чтобы определить кодировку \
         статистическим методом. Привет мир, как дела?"
            .repeat(4)
    }

    fn decode_rendered(bytes: Vec<u8>, path: &Path) -> String {
        let registry = DecoderRegistry::new();
        let format = detect_format(registry.as_slice(), Some(path), &bytes).expect("detect");
        let stream = registry
            .get(format_id(format))
            .expect("decoder")
            .decode(ByteSource::from_cursor(bytes), &DecodeCfg::default())
            .expect("decode");
        let mut output = Vec::new();
        render(stream, &mut output).expect("render");
        String::from_utf8(output).expect("utf8")
    }

    #[test]
    fn html_signatures_ignore_case_and_leading_space() {
        assert!(is_html_signature("<!DOCTYPE html><html>"));
        assert!(is_html_signature("  \n<HTML lang='en'>"));
        assert!(is_html_signature("<H1 CLASS=x>title</H1>"));
        assert!(is_html_signature("<table><tr><td>x</td></tr></table>"));
        assert!(is_html_signature("<pre>code</pre>"));
        assert!(!is_html_signature("<paragraph>text</paragraph>"));
        assert!(!is_html_signature("plain text"));
    }

    #[test]
    fn delimiter_detection_uses_fixed_tie_break_and_quotes() {
        assert_eq!(sniff_delimiter(b"a,b\nc,d\n"), Some(b','));
        assert_eq!(sniff_delimiter(b"a,b\nc,d"), Some(b','));
        assert_eq!(sniff_delimiter(b"a,b\nc,d,e"), None);
        assert_eq!(sniff_delimiter(b"a;b\nc;d\n"), Some(b';'));
        assert_eq!(sniff_delimiter(b"a\tb\nc\td\n"), Some(b'\t'));
        assert_eq!(sniff_delimiter(b"a,b;c\nd,e;f\n"), Some(b','));
        assert_eq!(sniff_delimiter(b"a,\"x,y\"\nb,\"z,w\"\n"), Some(b','));
        assert_eq!(sniff_delimiter(b"a,b\nc\n"), None);
        assert_eq!(sniff_delimiter(b"one line only"), None);
    }

    #[test]
    fn binary_and_empty_inputs() {
        assert!(is_binary(b"a\0b"));
        assert!(!is_binary(b""));
        assert!(!is_binary(b"plain text\n"));
        assert!(classify_head(b"a\0b", Some("txt")).is_err());
        assert!(classify_head(&[0x01; 64], Some("txt")).is_err());
    }

    #[test]
    fn content_beats_extension() {
        assert_eq!(
            classify_head(b"<html><body>x</body></html>", Some("csv")).unwrap(),
            FileFormat::Html
        );
        assert_eq!(
            classify_head(b"a,b\nc,d\n", Some("html")).unwrap(),
            FileFormat::Csv
        );
        assert_eq!(
            classify_head(b"plain text", Some("csv")).unwrap(),
            FileFormat::Csv
        );
        assert_eq!(
            classify_head(b"plain text", Some("txt")).unwrap(),
            FileFormat::Txt
        );
        assert_eq!(classify_head(b"plain text", None).unwrap(), FileFormat::Txt);
        assert!(classify_head(b"plain text", Some("docx")).is_err());
    }

    #[test]
    fn empty_input_follows_extension() {
        assert_eq!(classify_head(b"", None).unwrap(), FileFormat::Txt);
        assert_eq!(classify_head(b"", Some("txt")).unwrap(), FileFormat::Txt);
        assert_eq!(classify_head(b"", Some("csv")).unwrap(), FileFormat::Csv);
        assert_eq!(classify_head(b"", Some("html")).unwrap(), FileFormat::Html);
        assert_eq!(classify_head(b"", Some("htm")).unwrap(), FileFormat::Html);
        assert!(classify_head(b"", Some("bin")).is_err());
        assert!(classify_head(b"", Some("docx")).is_err());
    }

    #[test]
    fn bom_html_and_utf16_heads_are_classified() {
        let bom_html = [0xEF, 0xBB, 0xBF, b'<', b'h', b't', b'm', b'l', b'>'];
        assert_eq!(
            classify_head(&bom_html, Some("txt")).unwrap(),
            FileFormat::Html
        );

        let utf16_html = "<h1>Привет</h1>"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let mut head = vec![0xFF, 0xFE];
        head.extend_from_slice(&utf16_html);
        assert_eq!(classify_head(&head, Some("txt")).unwrap(), FileFormat::Html);
    }

    #[test]
    fn bom_csv_and_both_utf16_byte_orders_are_classified() {
        let mut utf8_csv = vec![0xEF, 0xBB, 0xBF];
        utf8_csv.extend_from_slice(b"a,b\nc,d\n");
        assert_eq!(
            classify_head(&utf8_csv, Some("txt")).unwrap(),
            FileFormat::Csv
        );

        for little_endian in [true, false] {
            assert_eq!(
                classify_head(
                    &utf16_with_bom("<table><tr><td>x</td></tr></table>", little_endian),
                    Some("csv")
                )
                .unwrap(),
                FileFormat::Html
            );
            assert_eq!(
                classify_head(&utf16_with_bom("a,b\nc,d\n", little_endian), Some("html")).unwrap(),
                FileFormat::Csv
            );
        }

        // A leading U+FEFF in the decoded text must not hide the HTML signature.
        let extra_bom = utf16_with_bom("\u{feff}<p>text</p>", true);
        assert_eq!(
            classify_head(&extra_bom, Some("txt")).unwrap(),
            FileFormat::Html
        );
    }

    #[test]
    fn binary_input_with_bom_is_rejected() {
        let mut utf8_nul = vec![0xEF, 0xBB, 0xBF];
        utf8_nul.extend_from_slice(&[b'<', b'p', b'>', 0, 0, 0]);
        assert!(classify_head(&utf8_nul, Some("txt")).is_err());

        let mut utf8_invalid = vec![0xEF, 0xBB, 0xBF];
        utf8_invalid.extend_from_slice(&[0xFF; 40]);
        assert!(classify_head(&utf8_invalid, Some("txt")).is_err());

        let mut utf16_controls = vec![0xFF, 0xFE];
        for _ in 0..64 {
            utf16_controls.extend_from_slice(&[0x01, 0x00]);
        }
        assert!(classify_head(&utf16_controls, Some("txt")).is_err());

        // Unpaired UTF-16 surrogates decode to more than 10% U+FFFD.
        let mut utf16_surrogates = vec![0xFE, 0xFF];
        for _ in 0..64 {
            utf16_surrogates.extend_from_slice(&[0xD8, 0x00]);
        }
        assert!(classify_head(&utf16_surrogates, Some("txt")).is_err());
    }

    #[test]
    fn windows_1251_html_and_csv_with_wrong_extension() {
        let cyrillic = russian_text();
        let path = Path::new("input.txt");

        for markup in [
            format!("<!DOCTYPE html><html lang=\"ru\"><body><p>{cyrillic}</p></body></html>"),
            format!("  <p>{cyrillic}</p>"),
            format!("<table><tr><td>{cyrillic}</td></tr></table>"),
        ] {
            let bytes = cp1251(&markup);
            for ext in [Some("txt"), Some("csv"), Some("html")] {
                assert_eq!(
                    classify_head(&bytes, ext).expect("classify"),
                    FileFormat::Html,
                    "ext {ext:?}"
                );
            }
            assert!(decode_rendered(bytes, path).contains(&cyrillic));
        }

        for (separator, delimiter) in [(',', b','), (';', b';')] {
            let source =
                format!("\"{cyrillic}\"{separator}значение\n\"{cyrillic}\"{separator}другое\n");
            let bytes = cp1251(&source);
            assert_eq!(sniff_delimiter(&bytes), Some(delimiter));
            for ext in [Some("txt"), Some("html"), Some("csv")] {
                assert_eq!(
                    classify_head(&bytes, ext).expect("classify"),
                    FileFormat::Csv,
                    "ext {ext:?}"
                );
            }
            let rendered = decode_rendered(bytes, path);
            assert!(rendered.contains(&cyrillic));
            assert!(rendered.contains("значение"));
        }
    }

    #[test]
    fn detection_is_stable_and_extension_case_insensitive() {
        let cyrillic = russian_text();
        let cases: Vec<(Vec<u8>, Option<&str>, FileFormat)> = vec![
            (
                cp1251(&format!("<p>{cyrillic}</p>")),
                Some("TXT"),
                FileFormat::Html,
            ),
            (
                cp1251(&format!("\"{cyrillic}\",x\n\"{cyrillic}\",y\n")),
                Some("HTML"),
                FileFormat::Csv,
            ),
            (
                b"<html><body>x</body></html>".to_vec(),
                Some("CSV"),
                FileFormat::Html,
            ),
            (b"a,b\nc,d\n".to_vec(), Some("HTML"), FileFormat::Csv),
            (b"plain text".to_vec(), Some("TXT"), FileFormat::Txt),
            (vec![], Some("HTML"), FileFormat::Html),
        ];
        for (head, ext, expected) in cases {
            for _ in 0..5 {
                assert_eq!(classify_head(&head, ext).expect("classify"), expected);
            }
        }
        assert!(classify_head(b"plain text", Some("BIN")).is_err());
    }
}
