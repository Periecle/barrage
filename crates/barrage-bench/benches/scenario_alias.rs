//! Per design §15.2: target ≤ 8 ns per `WeightedAlias::sample`.

use barrage_scenario::WeightedAlias;
use criterion::{Criterion, criterion_group, criterion_main};
use rand::SeedableRng;
use rand_xoshiro::Xoshiro256PlusPlus;
use std::hint::black_box;

fn bench_sample_small(c: &mut Criterion) {
    c.bench_function("alias/sample/4-buckets", |b| {
        let alias = WeightedAlias::new(&[1, 2, 3, 4]);
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xDEAD_BEEF);
        b.iter(|| {
            black_box(alias.sample(&mut rng));
        });
    });
}

fn bench_sample_large(c: &mut Criterion) {
    c.bench_function("alias/sample/64-buckets", |b| {
        let weights: Vec<u32> = (1..=64).collect();
        let alias = WeightedAlias::new(&weights);
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xDEAD_BEEF);
        b.iter(|| {
            black_box(alias.sample(&mut rng));
        });
    });
}

criterion_group!(benches, bench_sample_small, bench_sample_large);
criterion_main!(benches);
