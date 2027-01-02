//! Shared helpers for the synthetic throughput benchmark and the large-file memory test.

use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Arc;

use oryamd_core::{
    run_pipeline, ByteSource, ConvertOptions, DecodeCfg, DecodeError, DetectCfg, DetectMode,
    Format, OutputTarget, PipelineError, PipelineHooks, PipelineStats, RenderStats, Unsupported,
    BUFFER_DEFAULT_BYTES,
};
use oryamd_decoders::DecoderRegistry;
use tempfile::NamedTempFile;

pub(crate) const TXT_PATTERN: &[u8] = b"Quarterly report 42\n===================\n\n- alpha item\n- beta item\n\nName | Value | Note\n=====|=======|====\nrow-one | 1 | ok\nrow-two | 2 | ok\n\nEnd of section.\n";

pub(crate) const CSV_PATTERN: &[u8] =
    b"c0,c1,c2,c3,c4,c5,c6,c7,c8,c9\nv0,v1,v2,v3,v4,v5,v6,v7,v8,v9\nw0,w1,w2,w3,w4,w5,w6,w7,w8,w9\n";

#[allow(dead_code)]
pub(crate) const HTML_PATTERN: &[u8] = b"<article>\n<h1>Quarterly report</h1>\n<p>Hello <b>world</b>, this is a paragraph.</p>\n<ul>\n<li>alpha</li>\n<li>beta</li>\n</ul>\n<table><tr><th>Name</th><th>Value</th></tr><tr><td>one</td><td>1</td></tr></table>\n</article>\n";

pub(crate) fn generate(
    file: &mut NamedTempFile,
    pattern: &[u8],
    target_bytes: u64,
) -> std::io::Result<()> {
    let mut writer = BufWriter::with_capacity(256 * 1024, file.as_file_mut());
    let mut written = 0u64;
    while written < target_bytes {
        let take = (target_bytes - written).min(pattern.len() as u64) as usize;
        writer.write_all(&pattern[..take])?;
        written += take as u64;
    }
    writer.flush()
}

pub(crate) fn convert_from_path(
    input: &Path,
    format: Format,
    threads: usize,
    out: &mut dyn Write,
) -> Result<(RenderStats, PipelineStats), PipelineError> {
    let options = ConvertOptions {
        format,
        threads,
        detect: DetectMode::Auto,
        html_selector: None,
        output: OutputTarget::Stdout,
        ..Default::default()
    };
    let source = ByteSource::from_path(input, BUFFER_DEFAULT_BYTES)?;
    let decode_cfg = DecodeCfg::default();
    let detect_cfg = DetectCfg::default();
    let registry = Arc::new(DecoderRegistry::new());
    run_pipeline(
        source,
        Some(input),
        &options,
        &decode_cfg,
        &detect_cfg,
        pipeline_hooks(&registry),
        out,
    )
}

pub(crate) fn pipeline_hooks(registry: &Arc<DecoderRegistry>) -> PipelineHooks {
    let format_registry = Arc::clone(registry);
    let decoder_registry = Arc::clone(registry);
    PipelineHooks::new(
        Box::new(move |head, path| {
            oryamd_decoders::detect_format(format_registry.as_slice(), path, head)
        }),
        Box::new(move |src, file_format, cfg| {
            let id = oryamd_decoders::format_id(file_format);
            let decoder = decoder_registry.get(id).ok_or_else(|| {
                DecodeError::Unsupported(Unsupported::Format(format!("no decoder for '{id}'")))
            })?;
            decoder.decode(src, cfg)
        }),
        Box::new(oryamd_detect::analyze),
    )
}
