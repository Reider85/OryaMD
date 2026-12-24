//! Streaming pipeline orchestration with bounded channels and bounded parallelism.
//!
//! The stages are `source → format detect → decoder → detector → renderer → writer`.
//! Decoding, detection and the optional per-event work are injected by the
//! caller so that `oryamd-core` does not depend on the decoder or detector
//! crates. All events cross stage boundaries through bounded
//! [`crossbeam_channel`] channels, giving natural backpressure; with
//! `threads > 1` the work is spread over a rayon pool and reordered by index so
//! that the output is byte-for-byte identical to the single-threaded mode.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crossbeam_channel::{bounded, Receiver, Sender};
use rayon::prelude::*;

use crate::error::{ConfigError, DecodeError, IoError, PipelineError};
use crate::ir::{IrEvent, IrStream};
use crate::options::{ConvertOptions, DecodeCfg, DetectCfg, FileFormat, Format};
use crate::render::{RenderStats, Renderer};
use crate::source::ByteSource;
use crate::HEAD_SNIFF_BYTES;

/// Maximum number of IR events collected into one batch before it is submitted
/// to the rayon pool.
///
/// Kept small so a batch cannot inflate the in-flight event budget beyond
/// [`inflight_budget`]; `TableChunk` boundaries (`is_last`) still force an
/// immediate flush.
const BATCH_EVENTS: usize = 4;

/// Hook that resolves the input format from a sniffed head and an optional path.
pub type FormatDetectHook =
    dyn Fn(&[u8], Option<&Path>) -> Result<FileFormat, DecodeError> + Send + Sync;

/// Hook that creates an IR stream from a byte source and a resolved format.
pub type DecodeHook =
    dyn Fn(ByteSource, FileFormat, &DecodeCfg) -> Result<IrStream, DecodeError> + Send + Sync;

/// Hook that applies detectors to the whole IR stream, preserving event order.
pub type AnalyzeHook = dyn Fn(IrStream, &DetectCfg) -> IrStream + Send;

/// Deterministic per-event work, executed sequentially for `threads == 1` and
/// in parallel (with order restoration) for `threads > 1`.
pub type WorkHook = dyn Fn(IrEvent) -> IrEvent + Send + Sync;

/// Callbacks supplied to [`run_pipeline`].
pub struct PipelineHooks {
    /// Resolves the input format.
    pub detect_format: Box<FormatDetectHook>,
    /// Decodes the input into an IR stream.
    pub decode: Box<DecodeHook>,
    /// Applies heuristics to the IR stream.
    pub analyze: Box<AnalyzeHook>,
    /// Per-event work; use [`PipelineHooks::new`] for an identity default.
    pub work: Box<WorkHook>,
}

impl PipelineHooks {
    /// Builds hooks with an identity work callback.
    pub fn new(
        detect_format: Box<FormatDetectHook>,
        decode: Box<DecodeHook>,
        analyze: Box<AnalyzeHook>,
    ) -> Self {
        Self {
            detect_format,
            decode,
            analyze,
            work: Box::new(|event| event),
        }
    }

    /// Replaces the per-event work callback.
    pub fn with_work(mut self, work: Box<WorkHook>) -> Self {
        self.work = work;
        self
    }
}

/// Counters describing one pipeline run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipelineStats {
    /// Number of events delivered to the renderer.
    pub events: u64,
    /// Effective thread count from [`ConvertOptions`].
    pub threads: usize,
    /// Default capacity of each bounded channel (`2 * threads.max(1)` slots).
    /// The total number of in-flight events is capped at `2 * threads.max(1)`.
    pub channel_capacity: usize,
    /// Number of batches processed through the rayon pool.
    pub parallel_batches: u64,
}

/// An item travelling from the producer to the reordering stage.
type WorkItem = Result<(u64, Vec<IrEvent>), DecodeError>;

/// Returns the maximum number of IR events simultaneously in flight between
/// the decoder and the writer: producer batch + both bounded channels + rayon
/// work + renderer (§2.4, §3.5, BF-06).
///
/// Fixed at `2 * threads.max(1)` *events*, never `2 * threads * BATCH_EVENTS`:
/// the producer acquires one token per event before pulling it from `stream`
/// and the renderer releases one token after rendering it.
fn inflight_budget(threads: usize) -> usize {
    2 * threads.max(1)
}

/// Returns the default bounded-channel capacity (`2 * threads.max(1)` slots)
/// for `threads`; in-flight events are bounded separately by [`inflight_budget`].
fn channel_capacity(threads: usize) -> usize {
    inflight_budget(threads)
}

/// Logs the summary of a completed conversion to the configured subscriber.
fn log_finished(stats: &RenderStats) {
    tracing::info!(
        target: "oryamd_core::pipeline",
        blocks = stats.blocks,
        tables = stats.tables,
        table_rows = stats.table_rows,
        bytes_written = stats.bytes_written,
        "conversion finished"
    );
}

/// Joins a worker thread, reporting a panic as an I/O configuration error.
fn join_worker<T>(handle: JoinHandle<T>) -> Result<T, PipelineError> {
    handle
        .join()
        .map_err(|_| PipelineError::Io(IoError::config("pipeline worker thread panicked")))
}

/// Renders events arriving from the ordered channel, releasing one in-flight
/// token per rendered event. Dropping `tokens_tx` on error unblocks the producer.
fn render_received<W: Write>(
    mut renderer: Renderer<W>,
    ordered_rx: &Receiver<Result<IrEvent, DecodeError>>,
    tokens_tx: Sender<()>,
    stats: &mut PipelineStats,
) -> Result<RenderStats, PipelineError> {
    for event in ordered_rx {
        let event = event?;
        stats.events += 1;
        renderer.render_event(event)?;
        let _ = tokens_tx.send(());
    }
    Ok(renderer.finish()?)
}

/// Runs the full conversion pipeline.
///
/// `threads == 1` keeps every stage in the calling thread with no channel and
/// no rayon pool. `threads > 1` uses two bounded channels and a rayon pool; the
/// events are tagged with a monotonically increasing batch index and restored
/// to that order before reaching the renderer, so the Markdown bytes do not
/// depend on the thread count. At most `2 * threads.max(1)` events (including
/// batches and in-progress work) exist between the decoder and writer at once.
/// A fatal decoder or renderer error stops the pipeline, closes the channels
/// and joins all spawned threads.
pub fn run_pipeline(
    mut source: ByteSource,
    path: Option<&Path>,
    options: &ConvertOptions,
    decode_cfg: &DecodeCfg,
    detect_cfg: &DetectCfg,
    hooks: PipelineHooks,
    out: &mut dyn Write,
) -> Result<(RenderStats, PipelineStats), PipelineError> {
    options.validate()?;

    tracing::info!(
        target: "oryamd_core::pipeline",
        path = ?path,
        threads = options.threads,
        format = ?options.format,
        "conversion started"
    );

    let threads = options.threads;
    let capacity = channel_capacity(threads);
    let PipelineHooks {
        detect_format,
        decode,
        analyze,
        work,
    } = hooks;

    let format = match options.format {
        Format::Auto => {
            let head = source.read_head(HEAD_SNIFF_BYTES)?;
            detect_format(&head, path)?
        }
        Format::Txt => FileFormat::Txt,
        Format::Csv => FileFormat::Csv,
        Format::Html => FileFormat::Html,
    };

    if options.html_selector.is_some() && format != FileFormat::Html {
        return Err(PipelineError::Config(ConfigError::SelectorRequiresHtml));
    }

    tracing::debug!(
        target: "oryamd_core::pipeline",
        format = ?format,
        threads = threads,
        "source format resolved"
    );

    let stream = decode(source, format, decode_cfg)?;
    let mut stream = analyze(stream, detect_cfg);

    let renderer = Renderer::new(out);
    let mut stats = PipelineStats {
        events: 0,
        threads,
        channel_capacity: capacity,
        parallel_batches: 0,
    };

    if threads == 1 {
        let mut renderer = renderer;
        for event in stream {
            let event = work(event?);
            stats.events += 1;
            renderer.render_event(event)?;
        }
        let render_stats = renderer.finish()?;
        log_finished(&render_stats);
        return Ok((render_stats, stats));
    }

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|error| {
            PipelineError::Config(ConfigError::Other(format!("rayon pool: {error}")))
        })?;

    let (work_tx, work_rx) = bounded::<WorkItem>(capacity);
    let (ordered_tx, ordered_rx) = bounded::<Result<IrEvent, DecodeError>>(capacity);
    let (tokens_tx, tokens_rx) = bounded::<()>(inflight_budget(threads));
    for _ in 0..inflight_budget(threads) {
        let _ = tokens_tx.send(());
    }
    let parallel_batches = Arc::new(AtomicU64::new(0));
    let batches_for_worker = Arc::clone(&parallel_batches);

    let producer: JoinHandle<()> = std::thread::spawn(move || {
        let mut index = 0u64;
        let mut batch = Vec::with_capacity(BATCH_EVENTS);
        loop {
            // Acquire an in-flight slot before pulling the next event, so a
            // stalled writer bounds the decoder by `inflight_budget(threads)`.
            if tokens_rx.recv().is_err() {
                return;
            }
            let Some(event) = stream.next() else {
                break;
            };
            match event {
                Ok(event) => {
                    let ends_table = matches!(&event, IrEvent::TableChunk(chunk) if chunk.is_last);
                    batch.push(event);
                    if batch.len() >= BATCH_EVENTS || ends_table || work_tx.is_empty() {
                        if work_tx
                            .send(Ok((index, std::mem::take(&mut batch))))
                            .is_err()
                        {
                            return;
                        }
                        index += 1;
                    }
                }
                Err(error) => {
                    let _ = work_tx.send(Err(error));
                    return;
                }
            }
        }
        if !batch.is_empty() {
            let _ = work_tx.send(Ok((index, batch)));
        }
    });

    let reorder: JoinHandle<()> = std::thread::spawn(move || {
        for item in work_rx {
            match item {
                Err(error) => {
                    let _ = ordered_tx.send(Err(error));
                    return;
                }
                Ok((_index, batch)) => {
                    let processed =
                        pool.install(|| batch.into_par_iter().map(&work).collect::<Vec<_>>());
                    batches_for_worker.fetch_add(1, Ordering::Relaxed);
                    for event in processed {
                        if ordered_tx.send(Ok(event)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    });

    let render_result = render_received(renderer, &ordered_rx, tokens_tx, &mut stats);
    drop(ordered_rx);

    join_worker(producer)?;
    join_worker(reorder)?;

    stats.parallel_batches = parallel_batches.load(Ordering::Relaxed);
    let render_stats = render_result?;
    log_finished(&render_stats);
    Ok((render_stats, stats))
}
