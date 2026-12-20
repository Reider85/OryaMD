//! Format decoders for OryaMD (MVP: txt, csv, html).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod csv;
pub mod decoder;
pub mod detect;
pub mod encoding;
pub mod html;
pub mod txt;

pub use csv::CsvDecoder;
pub use decoder::{Decoder, DecoderRegistry};
pub use detect::{
    classify_head, detect_format, format_id, is_binary, is_html_signature, sniff_delimiter,
};
pub use encoding::{
    bom_encoding, decode_sample, decode_sample_auto, decode_to_utf8, decode_to_utf8_with_warnings,
    resolve_encoding, DecodingReader, EncodingWarning, ENCODING_SAMPLE_MAX_BYTES,
};
pub use html::HtmlDecoder;
pub use txt::TxtDecoder;

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "oryamd-decoders");
    }
}
