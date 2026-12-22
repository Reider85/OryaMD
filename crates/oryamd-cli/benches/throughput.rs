#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use oryamd_core::Format;
use tempfile::NamedTempFile;

#[path = "../tests/common/mod.rs"]
mod common;

fn throughput(c: &mut Criterion) {
    let cases = [
        ("txt", Format::Txt, common::TXT_PATTERN),
        ("csv", Format::Csv, common::CSV_PATTERN),
        ("html", Format::Html, common::HTML_PATTERN),
    ];

    for (name, format, pattern) in cases {
        let mut group = c.benchmark_group(name);
        for size_mib in [1u64, 16, 64] {
            let bytes = size_mib * 1024 * 1024;
            let mut input = NamedTempFile::new().expect("temporary input");
            common::generate(&mut input, pattern, bytes).expect("generate input");
            let path = input.path().to_owned();

            group.throughput(Throughput::Bytes(bytes));
            group.bench_with_input(BenchmarkId::from_parameter(size_mib), &path, |b, path| {
                let mut sink = Vec::new();
                b.iter(|| {
                    sink.clear();
                    common::convert_from_path(path, format.clone(), 1, &mut sink)
                        .expect("conversion failed");
                    black_box(sink.len());
                });
            });
        }
        group.finish();
    }
}

criterion_group!(benches, throughput);
criterion_main!(benches);
