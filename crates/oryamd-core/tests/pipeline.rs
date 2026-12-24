//! Integration tests for the streaming pipeline.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use oryamd_core::pipeline::{AnalyzeHook, DecodeHook, FormatDetectHook, WorkHook};
use oryamd_core::{
    run_pipeline, Align, Block, BlockKind, ByteSource, ConfigError, ConvertOptions, DecodeCfg,
    DecodeError, DetectCfg, FileFormat, Format, IrEvent, IrStream, PipelineError, PipelineHooks,
    SourceKind, Span, TableChunk,
};

fn paragraph(text: &str) -> IrEvent {
    IrEvent::Block(Block::new(
        BlockKind::Paragraph {
            spans: vec![Span::Text(text.to_string())],
        },
        SourceKind::Raw,
    ))
}

fn chunk(id: u64, first: bool, last: bool, row: &str) -> IrEvent {
    IrEvent::TableChunk(TableChunk {
        table_id: id,
        source: SourceKind::Raw,
        header: vec![Span::Text("A".into()), Span::Text("B".into())],
        rows: vec![vec![Span::Text(row.into()), Span::Text("x".into())]],
        align: vec![Align::None, Align::None],
        is_first: first,
        is_last: last,
        annotations: Default::default(),
    })
}

fn options(threads: usize) -> ConvertOptions {
    ConvertOptions {
        threads,
        ..Default::default()
    }
}

fn detect_hook() -> Box<FormatDetectHook> {
    Box::new(|_head, _path| Ok(FileFormat::Txt))
}

fn decode_hook(events: Vec<IrEvent>) -> Box<DecodeHook> {
    let slot = Mutex::new(Some(events));
    Box::new(move |_src, _format, _cfg| {
        let events = slot
            .lock()
            .expect("slots are not poisoned")
            .take()
            .expect("decoded once");
        let stream: IrStream = Box::new(events.into_iter().map(Ok::<IrEvent, DecodeError>));
        Ok(stream)
    })
}

fn analyze_hook() -> Box<AnalyzeHook> {
    Box::new(|stream, _cfg| stream)
}

fn run(
    threads: usize,
    hooks: PipelineHooks,
    out: &mut dyn Write,
) -> Result<oryamd_core::PipelineStats, PipelineError> {
    let (_, stats) = run_pipeline(
        ByteSource::from_cursor(Vec::new()),
        None,
        &options(threads),
        &DecodeCfg::default(),
        &DetectCfg::default(),
        hooks,
        out,
    )?;
    Ok(stats)
}

#[test]
fn zero_threads_is_rejected() {
    let mut out = Vec::new();
    let result = run(
        0,
        PipelineHooks::new(detect_hook(), decode_hook(vec![]), analyze_hook()),
        &mut out,
    );
    assert!(matches!(
        result,
        Err(PipelineError::Config(ConfigError::InvalidThreads(0)))
    ));
    assert!(out.is_empty());
}

#[test]
fn one_and_four_threads_produce_identical_bytes() {
    let events = vec![
        paragraph("one"),
        chunk(0, true, false, "r1"),
        chunk(0, false, false, "r2"),
        chunk(0, false, true, "r3"),
        paragraph("two"),
    ];
    let mut outputs = Vec::new();

    for threads in [1usize, 4] {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let work: Box<WorkHook> = Box::new(move |event| {
            counted.fetch_add(1, Ordering::SeqCst);
            match event {
                IrEvent::Block(mut block) => {
                    if let BlockKind::Paragraph { spans } = &mut block.kind {
                        for span in spans {
                            if let Span::Text(text) = span {
                                text.push('!');
                            }
                        }
                    }
                    IrEvent::Block(block)
                }
                other => other,
            }
        });
        let hooks = PipelineHooks::new(detect_hook(), decode_hook(events.clone()), analyze_hook())
            .with_work(work);
        let mut out = Vec::new();
        let stats = run(threads, hooks, &mut out).expect("pipeline succeeds");
        assert_eq!(stats.events, 5);
        assert_eq!(stats.threads, threads);
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        outputs.push(out);
    }

    assert_eq!(outputs[0], outputs[1]);
    let text = String::from_utf8(outputs[0].clone()).expect("valid UTF-8");
    assert!(text.contains("one!"));
    assert!(text.contains("two!"));
    assert!(text.contains("| r1 | x |"));
    assert!(text.contains("| r3 | x |"));
}

#[test]
fn empty_stream_produces_empty_output() {
    for threads in [1usize, 4] {
        let mut out = Vec::new();
        let stats = run(
            threads,
            PipelineHooks::new(detect_hook(), decode_hook(vec![]), analyze_hook()),
            &mut out,
        )
        .expect("empty pipeline succeeds");
        assert!(out.is_empty());
        assert_eq!(stats.events, 0);
    }
}

#[test]
fn explicit_format_skips_detection() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let detect: Box<FormatDetectHook> = Box::new(move |_head, _path| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(FileFormat::Txt)
    });
    let mut out = Vec::new();
    let (_, _) = run_pipeline(
        ByteSource::from_cursor(Vec::new()),
        None,
        &ConvertOptions {
            format: Format::Html,
            threads: 1,
            ..Default::default()
        },
        &DecodeCfg::default(),
        &DetectCfg::default(),
        PipelineHooks::new(detect, decode_hook(vec![paragraph("x")]), analyze_hook()),
        &mut out,
    )
    .expect("pipeline succeeds");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(String::from_utf8(out).expect("valid UTF-8"), "x\n");
}

#[test]
fn renderer_writes_before_the_input_is_exhausted() {
    let (notify, waiting) = mpsc::channel::<()>();
    let timed_out = Arc::new(AtomicBool::new(false));
    let timeout_flag = Arc::clone(&timed_out);
    let events = [paragraph("first"), paragraph("second")];
    let mut yielded = 0usize;
    let stream: IrStream = Box::new(std::iter::from_fn(move || {
        if yielded >= events.len() {
            return None;
        }
        if yielded == 1 && waiting.recv_timeout(Duration::from_secs(5)).is_err() {
            timeout_flag.store(true, Ordering::SeqCst);
        }
        yielded += 1;
        Some(Ok::<IrEvent, DecodeError>(events[yielded - 1].clone()))
    }));

    struct NotifyWriter(mpsc::Sender<()>);
    impl Write for NotifyWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.0.send(());
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let hooks = PipelineHooks::new(detect_hook(), decode_hook_stream(stream), analyze_hook());
    let mut writer = NotifyWriter(notify);
    run(4, hooks, &mut writer).expect("pipeline succeeds");
    assert!(
        !timed_out.load(Ordering::SeqCst),
        "second event was produced before the writer received the first one"
    );
}

fn decode_hook_stream(stream: IrStream) -> Box<DecodeHook> {
    let slot = Mutex::new(Some(stream));
    Box::new(move |_src, _format, _cfg| {
        Ok(slot.lock().expect("not poisoned").take().expect("once"))
    })
}

struct GatedWriter {
    notify: mpsc::Sender<()>,
    gate: mpsc::Receiver<()>,
}

impl Write for GatedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.notify
            .send(())
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error))?;
        self.gate
            .recv()
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn backpressure_bounds_inflight_events() {
    const EVENTS: usize = 400;

    for threads in [2usize, 4] {
        let budget = 2 * threads;
        let event = paragraph("x");
        let events: Vec<IrEvent> = (0..EVENTS).map(|_| event.clone()).collect();
        let produced = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&produced);
        let stream: IrStream = Box::new(events.into_iter().map(move |event| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok::<IrEvent, DecodeError>(event)
        }));

        let (notify, notified) = mpsc::channel::<()>();
        let (gate_tx, gate) = mpsc::channel::<()>();
        let monitor = Arc::clone(&produced);
        let peak = Arc::new(AtomicUsize::new(0));
        let peak_monitor = Arc::clone(&peak);
        let gate_thread = std::thread::spawn(move || {
            let mut written = 0usize;
            for _ in notified {
                written += 1;
                let in_flight = monitor.load(Ordering::SeqCst).saturating_sub(written);
                peak_monitor.fetch_max(in_flight, Ordering::SeqCst);
                assert!(
                    in_flight <= budget,
                    "in-flight events grew to {in_flight} (budget {budget})"
                );
                if gate_tx.send(()).is_err() {
                    break;
                }
            }
        });

        let hooks = PipelineHooks::new(detect_hook(), decode_hook_stream(stream), analyze_hook());
        let mut writer = GatedWriter { notify, gate };
        run(threads, hooks, &mut writer).expect("pipeline succeeds");
        drop(writer);
        gate_thread.join().expect("monitor did not panic");
        assert_eq!(produced.load(Ordering::SeqCst), EVENTS);
        assert!(
            peak.load(Ordering::SeqCst) >= 2,
            "stages did not overlap while the writer was stalled"
        );
    }
}

#[test]
fn single_thread_runs_every_stage_on_calling_thread() {
    let caller = std::thread::current().id();
    let work: Box<WorkHook> = Box::new(move |event| {
        assert_eq!(
            std::thread::current().id(),
            caller,
            "single-threaded pipeline dispatched work to another thread"
        );
        event
    });
    let events = vec![paragraph("a"), paragraph("b"), paragraph("c")];
    let hooks =
        PipelineHooks::new(detect_hook(), decode_hook(events), analyze_hook()).with_work(work);
    let mut out = Vec::new();
    let stats = run(1, hooks, &mut out).expect("pipeline succeeds");
    assert_eq!(stats.events, 3);
    assert_eq!(stats.parallel_batches, 0);
    assert_eq!(String::from_utf8(out).expect("utf8"), "a\n\nb\n\nc\n");
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "writer failed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn midstream_error_aborts_and_joins_workers() {
    let token = Arc::new(());
    let weak = Arc::downgrade(&token);

    for threads in [1usize, 4] {
        let stream_token = Arc::clone(&token);
        let events = vec![Ok(paragraph("a")), Ok(paragraph("b"))];
        let stream: IrStream = Box::new(events.into_iter().inspect(move |_| {
            let _keep_alive = &stream_token;
        }));
        let kept = Arc::clone(&token);
        let work: Box<WorkHook> = Box::new(move |event| {
            let _keep_alive = &kept;
            event
        });
        let hooks = PipelineHooks::new(detect_hook(), decode_hook_stream(stream), analyze_hook())
            .with_work(work);
        let result = run(threads, hooks, &mut FailingWriter);
        assert!(
            matches!(result, Err(PipelineError::Render(_))),
            "unexpected result: {result:?}"
        );
    }

    drop(token);
    assert!(
        weak.upgrade().is_none(),
        "a worker survived the aborted pipeline"
    );
}

#[test]
fn midstream_decode_error_closes_channels_and_joins_workers() {
    let token = Arc::new(());
    let weak = Arc::downgrade(&token);

    for threads in [1usize, 4] {
        let stream_token = Arc::clone(&token);
        let stream: IrStream = Box::new(
            vec![
                Ok(paragraph("a")),
                Ok(paragraph("b")),
                Err(DecodeError::Protocol("boom".into())),
            ]
            .into_iter()
            .inspect(move |_| {
                let _keep_alive = &stream_token;
            }),
        );
        let kept = Arc::clone(&token);
        let work: Box<WorkHook> = Box::new(move |event| {
            let _keep_alive = &kept;
            event
        });
        let hooks = PipelineHooks::new(detect_hook(), decode_hook_stream(stream), analyze_hook())
            .with_work(work);
        let mut out = Vec::new();
        let result = run(threads, hooks, &mut out);
        assert!(
            matches!(
                result,
                Err(PipelineError::Decode(DecodeError::Protocol(ref message)))
                    if message == "boom"
            ),
            "unexpected result: {result:?}"
        );
    }

    drop(token);
    assert!(
        weak.upgrade().is_none(),
        "a worker hook survived the aborted pipeline"
    );
}

#[test]
fn selector_is_rejected_after_auto_detection_of_non_html() {
    let options = ConvertOptions {
        format: Format::Auto,
        html_selector: Some("h1".into()),
        threads: 1,
        ..Default::default()
    };
    let mut out = Vec::new();
    let result = run_pipeline(
        ByteSource::from_cursor(b"plain text\n".to_vec()),
        None,
        &options,
        &DecodeCfg::default(),
        &DetectCfg::default(),
        PipelineHooks::new(detect_hook(), decode_hook(vec![]), analyze_hook()),
        &mut out,
    );
    assert!(matches!(
        result,
        Err(PipelineError::Config(ConfigError::SelectorRequiresHtml))
    ));
    assert!(out.is_empty());
}
