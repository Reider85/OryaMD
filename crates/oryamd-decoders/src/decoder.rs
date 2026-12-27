//! Decoder trait and the built-in decoder registry.

use oryamd_core::{ByteSource, DecodeCfg, DecodeError, IrStream};

/// A decoder that turns a byte source into a stream of IR events.
pub trait Decoder: Send + Sync {
    /// Stable identifier used by format detection and diagnostics.
    fn id(&self) -> &'static str;

    /// Returns `true` when the head sample or explicit extension suggests this format.
    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool;

    /// Decodes the source into IR events.
    fn decode(&self, src: ByteSource, cfg: &DecodeCfg) -> Result<IrStream, DecodeError>;
}

/// Registry containing exactly the MVP decoders: TXT, CSV and HTML.
pub struct DecoderRegistry {
    decoders: Vec<Box<dyn Decoder>>,
}

impl DecoderRegistry {
    /// Builds the standard MVP registry with a background HTML tokenizer.
    pub fn new() -> Self {
        Self::with_threads(2)
    }

    /// Builds the standard MVP registry for `threads` pipeline threads.
    ///
    /// For `threads == 1` the HTML decoder is polled in the calling thread
    /// with no background tokenizer worker; otherwise it uses one.
    pub fn with_threads(threads: usize) -> Self {
        let html: Box<dyn Decoder> = if threads == 1 {
            Box::new(crate::html::HtmlDecoder::single_threaded())
        } else {
            Box::new(crate::html::HtmlDecoder::new())
        };
        Self::from_decoders(vec![
            Box::new(crate::txt::TxtDecoder::new()),
            Box::new(crate::csv::CsvDecoder::new()),
            html,
        ])
    }

    /// Builds a registry from an explicit decoder list.
    pub fn from_decoders(decoders: Vec<Box<dyn Decoder>>) -> Self {
        Self { decoders }
    }

    /// Returns the registered decoders as a slice.
    pub fn as_slice(&self) -> &[Box<dyn Decoder>] {
        &self.decoders
    }

    /// Looks up a decoder by id.
    pub fn get(&self, id: &str) -> Option<&dyn Decoder> {
        self.decoders
            .iter()
            .find(|decoder| decoder.id() == id)
            .map(|decoder| decoder.as_ref())
    }

    /// Iterates over decoder ids in registration order.
    pub fn ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.decoders.iter().map(|decoder| decoder.id())
    }
}

impl Default for DecoderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use oryamd_core::FileFormat;

    use super::*;
    use crate::detect::{classify_head, detect_format};

    #[test]
    fn registry_contains_exactly_the_mvp_decoders() {
        let registry = DecoderRegistry::new();
        assert_eq!(registry.ids().collect::<Vec<_>>(), ["txt", "csv", "html"]);
        assert!(registry.get("txt").is_some());
        assert!(registry.get("csv").is_some());
        assert!(registry.get("html").is_some());
        assert!(registry.get("docx").is_none());
    }

    #[test]
    fn sniff_agrees_with_detect_format() {
        let registry = DecoderRegistry::new();
        let cyrillic = "Это пример русского текста в кодировке Windows-1251. \
                        Он содержит достаточно букв и слов, чтобы определить кодировку \
                        статистическим методом. Привет мир, как дела?"
            .repeat(4);
        let html_source = format!("<p>{cyrillic}</p>");
        let csv_source = format!("\"{cyrillic}\",x\n\"{cyrillic}\",y\n");
        let (cp1251_html, _, _) = encoding_rs::WINDOWS_1251.encode(&html_source);
        let (cp1251_csv, _, _) = encoding_rs::WINDOWS_1251.encode(&csv_source);
        let mut utf8_bom_html = vec![0xEF, 0xBB, 0xBF];
        utf8_bom_html.extend_from_slice(b"<html><body>x</body></html>");

        let cases: Vec<(Vec<u8>, Option<&str>, FileFormat)> = vec![
            (b"plain text".to_vec(), Some("txt"), FileFormat::Txt),
            (b"plain text".to_vec(), None, FileFormat::Txt),
            (b"a,b\nc,d\n".to_vec(), Some("txt"), FileFormat::Csv),
            (
                b"<html><body>x</body></html>".to_vec(),
                Some("txt"),
                FileFormat::Html,
            ),
            (
                b"<table><tr><td>x</td></tr></table>".to_vec(),
                Some("csv"),
                FileFormat::Html,
            ),
            (b"a,b\nc,d\n".to_vec(), Some("html"), FileFormat::Csv),
            (b"text".to_vec(), Some("csv"), FileFormat::Csv),
            (cp1251_html.into_owned(), Some("txt"), FileFormat::Html),
            (cp1251_csv.into_owned(), Some("txt"), FileFormat::Csv),
            (utf8_bom_html, Some("csv"), FileFormat::Html),
            (Vec::new(), Some("csv"), FileFormat::Csv),
        ];
        for (head, ext, expected) in cases {
            let path = ext.map(|ext| Path::new("input").with_extension(ext));
            let detected =
                detect_format(registry.as_slice(), path.as_deref(), &head).expect("detect");
            assert_eq!(detected, expected, "head: {:?}, ext: {:?}", head, ext);
            assert_eq!(classify_head(&head, ext).expect("classify"), expected);
            for decoder in registry.as_slice() {
                let expected_id = crate::detect::format_id(expected);
                assert_eq!(
                    decoder.sniff(&head, ext),
                    decoder.id() == expected_id,
                    "decoder {} disagrees for head {:?}",
                    decoder.id(),
                    head
                );
            }
        }

        for (head, ext) in [(b"a\0b".to_vec(), Some("txt")), (Vec::new(), Some("bin"))] {
            let path = ext.map(|ext| Path::new("input").with_extension(ext));
            assert!(detect_format(registry.as_slice(), path.as_deref(), &head).is_err());
            assert!(classify_head(&head, ext).is_err());
            for decoder in registry.as_slice() {
                assert!(!decoder.sniff(&head, ext));
            }
        }
    }

    #[test]
    fn missing_decoder_is_unsupported() {
        let registry = DecoderRegistry::from_decoders(Vec::new());
        assert!(detect_format(registry.as_slice(), None, b"plain text").is_err());
    }

    #[test]
    fn with_threads_one_decodes_html_in_the_calling_thread() {
        use std::io::{self, Cursor, Read};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        use oryamd_core::{ByteSource, DecodeCfg};

        struct ThreadCheckReader {
            expected: std::thread::ThreadId,
            other_thread: Arc<AtomicBool>,
            inner: Cursor<Vec<u8>>,
        }

        impl Read for ThreadCheckReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if std::thread::current().id() != self.expected {
                    self.other_thread.store(true, Ordering::SeqCst);
                }
                self.inner.read(buf)
            }
        }

        let caller = std::thread::current().id();
        let other_thread = Arc::new(AtomicBool::new(false));
        let source = ByteSource::from_reader(
            Box::new(ThreadCheckReader {
                expected: caller,
                other_thread: Arc::clone(&other_thread),
                inner: Cursor::new(b"<p>inline</p>".to_vec()),
            }),
            4096,
        );
        let registry = DecoderRegistry::with_threads(1);
        let stream = registry
            .get("html")
            .expect("html decoder")
            .decode(source, &DecodeCfg::default())
            .expect("decode");
        assert_eq!(stream.count(), 1);
        assert!(
            !other_thread.load(Ordering::SeqCst),
            "HTML tokenizer ran on a background thread with threads == 1"
        );
    }
}
