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
    /// Builds the standard MVP registry.
    pub fn new() -> Self {
        Self::from_decoders(vec![
            Box::new(crate::txt::TxtDecoder::new()),
            Box::new(crate::csv::CsvDecoder::new()),
            Box::new(crate::html::HtmlDecoder::new()),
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
        let cases: [(&[u8], Option<&str>, FileFormat); 7] = [
            (b"plain text", Some("txt"), FileFormat::Txt),
            (b"plain text", None, FileFormat::Txt),
            (b"a,b\nc,d\n", Some("txt"), FileFormat::Csv),
            (
                b"<html><body>x</body></html>",
                Some("txt"),
                FileFormat::Html,
            ),
            (
                b"<table><tr><td>x</td></tr></table>",
                Some("csv"),
                FileFormat::Html,
            ),
            (b"a,b\nc,d\n", Some("html"), FileFormat::Csv),
            (b"text", Some("csv"), FileFormat::Csv),
        ];
        for (head, ext, expected) in cases {
            let path = ext.map(|ext| Path::new("input").with_extension(ext));
            let detected =
                detect_format(registry.as_slice(), path.as_deref(), head).expect("detect");
            assert_eq!(detected, expected, "head: {:?}, ext: {:?}", head, ext);
            assert_eq!(classify_head(head, ext).expect("classify"), expected);
            for decoder in registry.as_slice() {
                let expected_id = crate::detect::format_id(expected);
                assert_eq!(
                    decoder.sniff(head, ext),
                    decoder.id() == expected_id,
                    "decoder {} disagrees for head {:?}",
                    decoder.id(),
                    head
                );
            }
        }
    }

    #[test]
    fn missing_decoder_is_unsupported() {
        let registry = DecoderRegistry::from_decoders(Vec::new());
        assert!(detect_format(registry.as_slice(), None, b"plain text").is_err());
    }
}
