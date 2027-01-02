//! Ignored large-file test: a full 1 GiB conversion with peak-heap accounting.
//!
//! The counting `GlobalAlloc` below is the single test-only exception to the
//! workspace `unsafe` rule (BF-12): it is scoped to this integration test
//! binary with `#[allow(unsafe_code)]` and safety comments. Library code keeps
//! `#![forbid(unsafe_code)]` (except the isolated `mmap` helper in `oryamd-core::source`,
//! which uses `#![deny(unsafe_code)]` + a local `#[allow(unsafe_code)]`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::fs;
use std::hint::black_box;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use oryamd_core::profile::DocProfile;
use oryamd_core::{
    run_pipeline, ByteSource, ConvertOptions, DecodeCfg, DetectCfg, DetectMode, FileFormat, Format,
    OutputTarget, BUFFER_DEFAULT_BYTES,
};
use oryamd_decoders::DecoderRegistry;
use tempfile::NamedTempFile;

#[path = "common/mod.rs"]
mod common;

struct CountingAllocator {
    current: AtomicI64,
    peak: AtomicI64,
    baseline: AtomicI64,
    /// Monotonic bytes requested since `reset`; unaffected by other threads
    /// deallocating, so unit assertions on accounting stay deterministic.
    allocated: AtomicI64,
}

impl CountingAllocator {
    const fn new() -> Self {
        Self {
            current: AtomicI64::new(0),
            peak: AtomicI64::new(0),
            baseline: AtomicI64::new(0),
            allocated: AtomicI64::new(0),
        }
    }

    fn reset(&self) {
        let current = self.current.load(Ordering::SeqCst);
        self.baseline.store(current, Ordering::SeqCst);
        self.peak.store(current, Ordering::SeqCst);
        self.allocated.store(0, Ordering::SeqCst);
    }

    fn note_alloc(&self, size: i64) {
        self.allocated.fetch_add(size, Ordering::SeqCst);
        let current = self.current.fetch_add(size, Ordering::SeqCst) + size;
        let mut peak = self.peak.load(Ordering::SeqCst);
        while current > peak {
            match self
                .peak
                .compare_exchange_weak(peak, current, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => break,
                Err(observed) => peak = observed,
            }
        }
    }

    fn peak_delta(&self) -> i64 {
        self.peak.load(Ordering::SeqCst) - self.baseline.load(Ordering::SeqCst)
    }
}

// SAFETY: `System` is a thread-safe global allocator that honours `Layout`
// alignment and size requirements. Every call forwards to `System` with the
// exact pointer/layout received from the Rust allocator API, and the atomic
// counters only observe successful allocations, so no aliasing, deallocation
// or alignment invariant is violated. `#[allow(unsafe_code)]` is limited to
// this test-only allocator (BF-12).
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `layout` is non-zero sized and valid per `GlobalAlloc::alloc`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            self.note_alloc(layout.size() as i64);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.current
            .fetch_sub(layout.size() as i64, Ordering::SeqCst);
        // SAFETY: `ptr` came from `System.alloc`/`System.realloc` with `layout`.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` is live with `layout` and `System` preserves contents.
        let ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !ptr.is_null() {
            self.current
                .fetch_sub(layout.size() as i64, Ordering::SeqCst);
            self.note_alloc(new_size as i64);
        }
        ptr
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator::new();

static MEASUREMENT_LOCK: Mutex<()> = Mutex::new(());

/// Serializes all tests in this binary so concurrent threads cannot perturb
/// the process-wide counting allocator baseline and peak.
fn measurement_guard() -> std::sync::MutexGuard<'static, ()> {
    MEASUREMENT_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

#[test]
fn counting_allocator_tracks_peak() {
    let _guard = measurement_guard();
    ALLOCATOR.reset();

    // A 4 MiB buffer keeps the peak assertion above concurrent test-harness
    // allocator noise; `allocated` is monotonic and exact per request.
    let mut values = vec![7u8; 4 * 1024 * 1024];
    black_box(&values);
    assert!(
        ALLOCATOR.peak_delta() >= 2 * 1024 * 1024,
        "peak delta did not include the allocated vector"
    );
    let after_alloc = ALLOCATOR.allocated.load(Ordering::SeqCst);
    assert!(
        after_alloc >= 4 * 1024 * 1024,
        "alloc was not accounted for"
    );

    values.resize(8 * 1024 * 1024, 9u8);
    black_box(&values);
    assert!(
        ALLOCATOR.allocated.load(Ordering::SeqCst) >= after_alloc + 4 * 1024 * 1024,
        "realloc was not accounted for"
    );
    assert!(ALLOCATOR.peak_delta() >= 4 * 1024 * 1024);

    let before_drop = ALLOCATOR.current.load(Ordering::SeqCst);
    drop(values);
    assert!(
        ALLOCATOR.current.load(Ordering::SeqCst) <= before_drop - 4 * 1024 * 1024,
        "dealloc was not accounted for"
    );
}

#[test]
fn generator_is_deterministic_for_a_fixed_size_and_pattern() {
    let _guard = measurement_guard();
    let mut first = NamedTempFile::new().expect("first temp file");
    let mut second = NamedTempFile::new().expect("second temp file");
    let size = 64 * 1024;

    common::generate(&mut first, common::TXT_PATTERN, size).expect("generate first");
    common::generate(&mut second, common::TXT_PATTERN, size).expect("generate second");

    let a = fs::read(first.path()).expect("read first");
    let b = fs::read(second.path()).expect("read second");
    assert_eq!(a, b);
    assert_eq!(a.len() as u64, size);
}

/// Decremented and signalled when a worker thread exits, proving the thread
/// has finished (including thread-local destructors) and was not left behind.
/// Rayon signals pool termination asynchronously on `ThreadPool::drop`, so the
/// test waits for these exit events rather than assuming synchronous joins.
struct ThreadExitGuard {
    live: Arc<AtomicUsize>,
    exited: mpsc::Sender<()>,
}

impl Drop for ThreadExitGuard {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
        let _ = self.exited.send(());
    }
}

thread_local! {
    static WORKER_EXIT_GUARD: RefCell<Option<ThreadExitGuard>> = const { RefCell::new(None) };
}

#[test]
fn conversion_joins_all_workers() {
    let _guard = measurement_guard();
    let caller = std::thread::current().id();
    let live_workers = Arc::new(AtomicUsize::new(0));
    let seen_threads = Arc::new(Mutex::new(Vec::<ThreadId>::new()));
    let (exited_tx, exited_rx) = mpsc::channel::<()>();
    let registry = Arc::new(DecoderRegistry::new());
    let mut input = NamedTempFile::new().expect("temporary input");
    common::generate(&mut input, common::TXT_PATTERN, 64 * 1024).expect("generate input");

    for threads in [1usize, 4] {
        let live = Arc::clone(&live_workers);
        let seen = Arc::clone(&seen_threads);
        let exited = exited_tx.clone();
        let token = Arc::new(());
        let weak = Arc::downgrade(&token);
        let kept = Arc::clone(&token);
        let work = Box::new(move |event| {
            let _keep_alive = &kept;
            let id = std::thread::current().id();
            if id != caller {
                {
                    let mut seen = seen.lock().expect("thread id list");
                    if !seen.contains(&id) {
                        seen.push(id);
                    }
                }
                WORKER_EXIT_GUARD.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    if slot.is_none() {
                        live.fetch_add(1, Ordering::SeqCst);
                        *slot = Some(ThreadExitGuard {
                            live: Arc::clone(&live),
                            exited: exited.clone(),
                        });
                    }
                });
            }
            event
        });
        let hooks = common::pipeline_hooks(&registry).with_work(work);
        let options = ConvertOptions {
            format: Format::Txt,
            threads,
            detect: DetectMode::Auto,
            html_selector: None,
            output: OutputTarget::Stdout,
            ..Default::default()
        };
        let source = ByteSource::from_path(input.path(), BUFFER_DEFAULT_BYTES).expect("source");
        let mut output = Vec::new();
        let (_, stats) = run_pipeline(
            source,
            Some(input.path()),
            &options,
            &DecodeCfg::default(),
            &DetectCfg::default(),
            hooks,
            &mut output,
        )
        .expect("conversion succeeds");

        assert_eq!(stats.threads, threads);
        assert!(
            !output.is_empty(),
            "{threads}-thread conversion produced no output"
        );
        drop(token);
        assert!(
            weak.upgrade().is_none(),
            "a work hook survived {threads}-thread conversion"
        );
        // Every non-caller thread that ran `work` installed exactly one guard
        // and sends one signal when it exits; decrement happens before send.
        let expected_exits = seen_threads.lock().expect("thread id list").len();
        for _ in 0..expected_exits {
            exited_rx
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("a worker thread survived {threads}-thread conversion"));
        }
        assert_eq!(
            live_workers.load(Ordering::SeqCst),
            0,
            "a worker thread survived {threads}-thread conversion"
        );
        let distinct = seen_threads.lock().expect("thread id list").len();
        if threads == 1 {
            assert_eq!(distinct, 0, "single-threaded conversion spawned a worker");
        } else {
            assert!(
                distinct >= 2,
                "multi-threaded conversion did not use parallel workers"
            );
        }
    }
}

fn configured_bytes() -> u64 {
    std::env::var("ORYAMD_LARGE_FILE_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(1024 * 1024 * 1024)
}

#[test]
#[ignore = "full 1 GiB synthetic memory test"]
fn large_files_convert_with_bounded_heap() {
    let _guard = measurement_guard();
    let bytes = configured_bytes();
    let limit = 64 * 1024 * 1024;
    let cases = [
        ("txt", Format::Txt, common::TXT_PATTERN),
        ("csv", Format::Csv, common::CSV_PATTERN),
    ];

    for (name, format, pattern) in cases {
        let mut input = NamedTempFile::new().expect("temporary input");
        common::generate(&mut input, pattern, bytes).expect("generate input");
        let mut output = NamedTempFile::new().expect("temporary output");

        ALLOCATOR.reset();
        let started = Instant::now();
        {
            let mut writer = BufWriter::with_capacity(1024 * 1024, output.as_file_mut());
            common::convert_from_path(input.path(), format, 1, &mut writer)
                .unwrap_or_else(|error| panic!("{name} conversion failed: {error}"));
            writer.flush().expect("flush output");
        }
        let elapsed = started.elapsed();
        let peak = ALLOCATOR.peak_delta();

        assert!(
            peak <= limit,
            "{name}: peak heap delta {peak} bytes exceeds {limit} bytes"
        );
        let written = fs::metadata(output.path()).expect("output metadata").len();
        assert!(written > 0, "{name}: output is empty");

        let mib = bytes as f64 / (1024.0 * 1024.0);
        let secs = elapsed.as_secs_f64();
        println!(
            "{name}: {mib:.0} MiB in {secs:.2}s -> {:.1} MiB/s, peak heap delta {} MiB",
            mib / secs,
            peak / (1024 * 1024)
        );
    }
}

#[test]
#[ignore = "full 1 GiB synthetic profile memory test"]
fn profile_scan_of_large_files_uses_bounded_heap() {
    let _guard = measurement_guard();
    let bytes = configured_bytes();
    let limit = 64 * 1024 * 1024;
    let cases = [
        ("txt", Format::Txt, common::TXT_PATTERN),
        ("csv", Format::Csv, common::CSV_PATTERN),
    ];

    for (name, format, pattern) in cases {
        let mut input = NamedTempFile::new().expect("temporary input");
        common::generate(&mut input, pattern, bytes).expect("generate input");

        ALLOCATOR.reset();
        let started = Instant::now();
        let mut source = ByteSource::from_path(input.path(), BUFFER_DEFAULT_BYTES).expect("source");
        let file_format = match format {
            Format::Txt => FileFormat::Txt,
            Format::Csv => FileFormat::Csv,
            _ => unreachable!("large-file cases are txt and csv"),
        };
        let profile = DocProfile::scan(&mut source, file_format, &DecodeCfg::default())
            .expect("profile scan");
        let elapsed = started.elapsed();
        let peak = ALLOCATOR.peak_delta();

        assert!(
            peak <= limit,
            "{name}: profile peak heap delta {peak} bytes exceeds {limit} bytes"
        );
        assert!(profile.complete, "{name}: profile must be complete");
        assert_eq!(profile.bytes, bytes, "{name}: byte count mismatch");
        assert!(profile.lines > 0, "{name}: profile saw no lines");

        let mib = bytes as f64 / (1024.0 * 1024.0);
        let secs = elapsed.as_secs_f64();
        println!(
            "{name}: profile {mib:.0} MiB in {secs:.2}s -> {:.1} MiB/s, peak heap delta {} MiB",
            mib / secs,
            peak / (1024 * 1024)
        );
    }
}
