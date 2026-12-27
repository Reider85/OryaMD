//! No-panic coverage for malformed and truncated inputs across MVP formats.

use oryamd_core::{ByteSource, DecodeCfg};
use oryamd_decoders::{
    classify_head, detect_format, CsvDecoder, Decoder, DecoderRegistry, HtmlDecoder, TxtDecoder,
};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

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

    #[test]
    fn random_bytes_never_panic_in_html_decode(
        bytes in prop::collection::vec(any::<u8>(), 0..2048)
    ) {
        let cfg = DecodeCfg::default();
        let stream = HtmlDecoder::single_threaded()
            .decode(ByteSource::from_cursor(bytes), &cfg)
            .expect("HTML decoder accepts any byte sequence");
        for event in stream {
            let _ = event;
        }
    }
}

/// Three reference HTML documents covering tables, code, inline markup,
/// entities, void elements and malformed/unclosed tags.
const REFERENCE_HTML: [&[u8]; 3] = [
    b"<!doctype html><html><body><h1>Title</h1>\
      <table><tr><th>a</th><th colspan=\"2\">b</th></tr>\
      <tr><td>1</td><td>x<br>y</td><td>3</td></tr></table></body></html>",
    b"<div class=\"wrap\"><pre><code class=\"language-rust\">fn main() { println!(\"hi &amp;\"); }\
      </code></pre><a href=\"/p?a=1&amp;b=2\">link &lt;x&gt;</a>\
      <img src=\"x\" alt=\"a &quot;b&quot;\"></div>",
    b"<ul><li>one<em>two<b>three</li><li><table><tr><td>unclosed\
      <script>if (a < b) { alert('x'); }</script>",
];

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

#[test]
fn truncated_html_prefixes_never_panic() {
    let cfg = DecodeCfg::default();
    for (index, sample) in REFERENCE_HTML.iter().enumerate() {
        for length in 0..=sample.len() {
            let head = &sample[..length];
            let _ = classify_head(head, Some("html"));
            let stream = HtmlDecoder::single_threaded()
                .decode(ByteSource::from_cursor(head.to_vec()), &cfg)
                .unwrap_or_else(|error| panic!("sample {index} prefix {length}: {error}"));
            for event in stream {
                let _ = event;
            }
            // Cover the background-tokenizer path on a bounded subset of
            // prefixes without spawning a thread for every single prefix.
            if length % 16 == 0 {
                let stream = HtmlDecoder::new()
                    .decode(ByteSource::from_cursor(head.to_vec()), &cfg)
                    .unwrap_or_else(|error| {
                        panic!("background sample {index} prefix {length}: {error}")
                    });
                for event in stream {
                    let _ = event;
                }
            }
        }
    }
}
