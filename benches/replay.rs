use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};
use nasdaq_parser::book::LimitOrderBook;
use nasdaq_parser::engine::replay;
use nasdaq_parser::parser::{decode, Frames};
use nasdaq_parser::synth;

const MESSAGES: u64 = 1_000_000;

fn stream() -> Vec<u8> {
    let mut data = Vec::new();
    synth::generate(&mut data, MESSAGES, 42).unwrap();
    data
}

/// Framing + decoding only: the upper bound on what the book can reach.
fn bench_decode(c: &mut Criterion) {
    let data = stream();
    let mut group = c.benchmark_group("itch");
    group.throughput(Throughput::Elements(MESSAGES));
    group.bench_function("decode_only", |b| {
        b.iter(|| {
            let mut decoded = 0u64;
            for frame in Frames::new(black_box(&data)) {
                decoded += decode(frame).is_some() as u64;
            }
            decoded
        })
    });
    group.finish();
}

/// Full pipeline: decode + order map + price ladders + statistics.
fn bench_replay(c: &mut Criterion) {
    let data = stream();
    let mut group = c.benchmark_group("itch");
    group.throughput(Throughput::Elements(MESSAGES));
    group.bench_function("replay_into_book", |b| {
        b.iter(|| {
            let mut book = LimitOrderBook::with_capacity(1 << 20);
            replay(black_box(&data), &mut book)
        })
    });
    group.finish();
}

criterion_group!(benches, bench_decode, bench_replay);
criterion_main!(benches);
