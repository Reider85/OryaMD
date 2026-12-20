//! No-panic coverage for malformed and truncated inputs across MVP formats.

use oryamd_core::{ByteSource, DecodeCfg};
use oryamd_decoders::{
    classify_head, detect_format, CsvDecoder, Decoder, DecoderRegistry, TxtDecoder,
};
use proptest::prelude::*;

proptest! {
    #[test]
    fn random_bytes_never_panic_in_detection(
        bytes in prop::collection::vec(any::<u8>(), 0..2048)
    ) {
        for ext in [None, Some("txt"), Some("csv"), Some("html"), Some("bin")] {
            let _ = classify_head(&bytes, ext);
        }
        let registry = DecoderRegistry::new();
        let _ = detect_format(
            registry.as_slice(),
            Some(std::path::Path::new("input.txt")),
            &bytes,
        );
        for decoder in registry.as_slice() {
            let _ = decoder.sniff(&bytes, Some("txt"));
        }
    }

    #[test]
    fn random_bytes_never_panic_in_txt_decode(
        bytes in prop::collection::vec(any::<u8>(), 0..2048)
    ) {
        let cfg = DecodeCfg::default();
        if let Ok(stream) = TxtDecoder::new().decode(ByteSource::from_cursor(bytes.clone()), &cfg) {
            for event in stream {
                let _ = event;
            }
        }
        if let Ok(stream) = CsvDecoder::new().decode(ByteSource::from_cursor(bytes), &cfg) {
            for event in stream {
                let _ = event;
            }
        }
    }
}

#[test]
fn truncated_samples_never_panic() {
    let samples: [&[u8]; 3] = [
        b"hello world\nsecond paragraph\n",
        b"a,b\nc,d\n",
        b"<html><body>hi</body></html>",
    ];
    let cfg = DecodeCfg::default();
    for sample in samples {
        for length in 0..=sample.len() {
            let head = &sample[..length];
            let _ = classify_head(head, Some("txt"));
            if let Ok(stream) =
                TxtDecoder::new().decode(ByteSource::from_cursor(head.to_vec()), &cfg)
            {
                for event in stream {
                    let _ = event;
                }
            }
            if let Ok(stream) =
                CsvDecoder::new().decode(ByteSource::from_cursor(head.to_vec()), &cfg)
            {
                for event in stream {
                    let _ = event;
                }
            }
        }
    }
}
