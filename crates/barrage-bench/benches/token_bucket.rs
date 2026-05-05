//! Per design §15.2: target ≤ 30 ns for an immediate `poll_acquire`.

use barrage_core::TokenBucket;
use criterion::{criterion_group, criterion_main, Criterion};
use std::hint::black_box;

fn bench_immediate_acquire(c: &mut Criterion) {
    c.bench_function("token_bucket/poll_acquire/immediate", |b| {
        let mut bucket = TokenBucket::new(1_000_000.0, 0.1, 0);
        b.iter(|| {
            // Pre-refill to keep tokens topped up; we measure the take, not
            // the refill stall.
            black_box(bucket.poll_acquire(black_box(0)));
        });
    });
}

fn bench_drained_acquire(c: &mut Criterion) {
    c.bench_function("token_bucket/poll_acquire/empty", |b| {
        let mut bucket = TokenBucket::new(1.0, 0.001, 0);
        // Burn the burst.
        let _ = bucket.poll_acquire(0);
        b.iter(|| {
            // Now bucket is empty; poll returns SleepFor.
            black_box(bucket.poll_acquire(black_box(0)));
        });
    });
}

criterion_group!(benches, bench_immediate_acquire, bench_drained_acquire);
criterion_main!(benches);
