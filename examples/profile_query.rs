//! Run one workload query in a loop, for a profiler:
//! `profile_query <workload.json> <query index> <iterations>`. No database
//! rows (the schema only), so it measures the executor.
use std::sync::Arc;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let w: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&a[1]).unwrap()).unwrap();
    let defs: Vec<ormize::Definition> = serde_json::from_value(w["definitions"].clone()).unwrap();
    let registry = Arc::new(ormize::Registry::new(defs).unwrap());
    let schema = gqlize::try_build(&registry, &gqlize::SchemaOptions::default()).unwrap();
    let conn = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    let exec = gqlize::exec::Executor::new(
        schema,
        Arc::new(gqlize::engine::Engine::new(registry, conn)),
    );
    let q = w["queries"][a[2].parse::<usize>().unwrap()]["query"]
        .as_str()
        .unwrap();
    let n: usize = a[3].parse().unwrap();
    let t = std::time::Instant::now();
    for _ in 0..n {
        std::hint::black_box(exec.execute(gqlize::exec::Request::new(q)).await);
    }
    eprintln!("{:.3} ms/op", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
}
