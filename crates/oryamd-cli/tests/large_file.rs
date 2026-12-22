//! Ignored large-file test: a full 1 GiB conversion with peak-heap accounting.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::hint::black_box;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use oryamd_core::Format;
use tempfile::NamedTempFile;

#[path = "common/mod.rs"]
mod common;

struct CountingAllocator {
    current: AtomicI64,
    peak: AtomicI64,
    baseline: AtomicI64,
}

impl CountingAllocator {
    const fn new() -> Self {
        Self {
            current: AtomicI64::new(0),
            peak: AtomicI64::new(0),
            baseline: AtomicI64::new(0),
        }
    }

    fn reset(&self) {
        let current = self.current.load(Ordering::SeqCst);
        self.baseline.store(current, Ordering::SeqCst);
        self.peak.store(current, Ordering::SeqCst);
    }

    fn note_alloc(&self, size: i64) {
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

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            self.note_alloc(layout.size() as i64);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.current
            .fetch_sub(layout.size() as i64, Ordering::SeqCst);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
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

#[test]
fn counting_allocator_tracks_peak() {
    let _guard = MEASUREMENT_LOCK.lock().expect("measurement lock");
    ALLOCATOR.reset();

    let values = vec![7u8; 256 * 1024];
    black_box(&values);
    assert!(ALLOCATOR.peak_delta() >= 256 * 1024);

    let before_drop = ALLOCATOR.current.load(Ordering::SeqCst);
    drop(values);
    assert!(ALLOCATOR.current.load(Ordering::SeqCst) < before_drop);
}

#[test]
fn generator_is_deterministic_for_a_fixed_size_and_pattern() {
    let _guard = MEASUREMENT_LOCK.lock().expect("measurement lock");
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
    let _guard = MEASUREMENT_LOCK.lock().expect("measurement lock");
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
