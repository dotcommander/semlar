use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use sem::{Embedder, default_model_dir};
use std::hint::black_box;

fn long_documents(c: &mut Criterion) {
    let model = Embedder::load(&default_model_dir().unwrap()).unwrap();
    let mut group = c.benchmark_group("warm_embed");
    for words in [256, 4096, 65536] {
        let docs = ["orchard ".repeat(words)];
        group.bench_with_input(BenchmarkId::from_parameter(words), &docs, |b, docs| {
            b.iter(|| model.embed(black_box(docs)).unwrap());
        });
    }
    group.finish();
}

criterion_group!(benches, long_documents);
criterion_main!(benches);
