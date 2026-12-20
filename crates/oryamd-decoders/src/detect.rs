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
/// Content wins when it contradicts the extension. Plain non-binary input
/// falls back to TXT; an unknown extension without signatures is unsupported.
pub fn classify_head(head: &[u8], ext: Option<&str>) -> Result<FileFormat, DecodeError> {
    let has_bom = bom_encoding(head).is_some();
    if !has_bom && is_binary(head) {
        tracing::debug!(
            target: "oryamd_decoders::detect",
            "binary head rejected without a text BOM"
        );
        return Err(unsupported("binary input without a text BOM"));
    }
    let decoded = if has_bom {
        decode_sample_auto(head)
    } else {
        None
    };
    let text_bytes = decoded.as_deref().map_or(head, |text| text.as_bytes());
    let text = match std::str::from_utf8(text_bytes) {
        Ok(text) => text,
        Err(_) => {
            tracing::warn!(
                target: "oryamd_decoders::detect",
                "head sample is not valid UTF-8; content signatures were skipped"
            );
            ""
        }
    };
    let format = if is_html_signature(text) {
        FileFormat::Html
    } else if sniff_delimiter(text_bytes).is_some() {
        FileFormat::Csv
    } else {
        match ext {
            Some("csv") => FileFormat::Csv,
            Some("html" | "htm") => FileFormat::Html,
            Some("txt") | None => FileFormat::Txt,
            Some(other) => return Err(unsupported(format!("unknown extension: {other}"))),
        }
    };
    tracing::debug!(
        target: "oryamd_decoders::detect",
        extension = ext.unwrap_or("<none>"),
        head = oryamd_core::bounded_fragment(text, 200),
        format = format_id(format),
        "format detected"
    );
    Ok(format)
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
    use super::*;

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
}
