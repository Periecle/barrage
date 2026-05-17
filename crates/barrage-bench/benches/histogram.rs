//! Per design §15.2: target ≤ 30 ns for `record_correct`.

use barrage_metrics::CoreMetrics;
use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

fn bench_record_correct(c: &mut Criterion) {
    c.bench_function("hdr/record_correct/uniform", |b| {
        let mut metrics = CoreMetrics::new();
        let key = (0, 0);
        b.iter(|| {
            metrics.record_request(black_box(key), 1_000, 1_000, Some(5_000));
        });
    });
}

fn bench_record_service_only(c: &mut Criterion) {
    c.bench_function("hdr/record_request/service_only", |b| {
        let mut metrics = CoreMetrics::new();
        let key = (0, 0);
        b.iter(|| {
            metrics.record_request(black_box(key), 1_000, 1_000, None);
        });
    });
}

criterion_group!(benches, bench_record_correct, bench_record_service_only);
criterion_main!(benches);
