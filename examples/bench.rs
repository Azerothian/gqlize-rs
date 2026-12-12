//! The Rust side of the gqlize vs gqlize-rs benchmark (`bench/run.sh`):
//! the same workload as `bench/bench.ts`, through [`Executor::execute`]
//! (parse, validate, execute), in process, no HTTP.
//!
//! ```sh
//! cargo run --release --example bench -- bench/workload.json
//! ```
//!
//! Prints one JSON line per query: `{ impl, dialect, name, first, seq, conc }`.
//! `BENCH_PG=postgres://user:pass@host:port` runs on Postgres (a database of
//! its own, dropped afterwards; needs `--features postgres`); otherwise SQLite
//! in memory (one connection).
//!
//! `BENCH_ADAPTER` picks how gqlize-rs reaches the database:
//! `seaorm-entities` (default: SeaORM entities on ormize's SeaORM adapter),
//! `seaorm` (the workload's gqlize definitions on the SeaORM adapter) or
//! `diesel` (the same definitions on ormize's Diesel adapter; needs
//! `--features diesel`). `BENCH_PG_REPLICAS` (comma-separated postgres://
//! servers streaming from BENCH_PG's) sends reads to them
//! (`Engine::with_read_replicas`, on the same adapter).
//!
//! `BENCH_SQLITE_FILE=<path>`: SQLite on that file (WAL, a pool of
//! `BENCH_POOL` connections) instead of in memory.
//!
//! `mem` (Linux): the process's resident memory before a query's runs, its
//! peak over them (the kernel's high-water mark, reset per query) and after
//! them, in MiB.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::{Definition, Models, Registry, SchemaOptions};
use ormize::adapter::Pool;
use ormize::describe;
use ormize::read::to_columns;
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};
use serde_json::{json, Value};

mod item {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
        #[sea_orm(has_many)]
        pub tasks: HasMany<super::task::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod task {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Tasks")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        #[sea_orm(default_value = false)]
        pub done: bool,
        #[sea_orm(column_name = "itemId")]
        pub item_id: Option<i32>,
        #[sea_orm(belongs_to, from = "item_id", to = "id")]
        pub item: HasOne<super::item::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

fn stats(mut lat: Vec<u64>, seconds: f64, errors: usize) -> Value {
    lat.sort_unstable();
    if lat.is_empty() {
        return json!({ "ops": 0.0, "p50_us": 0, "p99_us": 0, "n": 0, "errors": errors });
    }
    let q = |p: f64| lat[((lat.len() as f64 * p) as usize).min(lat.len() - 1)];
    json!({ "ops": lat.len() as f64 / seconds, "p50_us": q(0.5), "p99_us": q(0.99), "n": lat.len(), "errors": errors })
}

/// VmRSS / VmHWM in MiB.
fn memory() -> (f64, f64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = |k: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(k)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    (kb("VmRSS") / 1024.0, kb("VmHWM") / 1024.0)
}

/// Reset the peak (VmHWM) to the current RSS.
fn reset_peak() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

async fn run(exec: &Executor, query: &str) -> Value {
    let r = exec.execute(Request::new(query)).await.into_json();
    assert!(r.get("errors").is_none(), "{r}");
    r
}

#[tokio::main]
async fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: bench <workload.json>");
    let w: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let pool_size: u32 = std::env::var("BENCH_POOL")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(10);

    let (dialect, conn, admin, db): (&str, DatabaseConnection, Option<DatabaseConnection>, String) =
        match std::env::var("BENCH_PG").ok().filter(|u| !u.is_empty()) {
            Some(url) => {
                let db = format!("bench_rs_{}", std::process::id());
                let admin = Database::connect(format!("{url}/postgres")).await.unwrap();
                admin
                    .execute_unprepared(&format!("CREATE DATABASE \"{db}\""))
                    .await
                    .unwrap();
                let mut o = ConnectOptions::new(format!("{url}/{db}"));
                o.max_connections(pool_size).sqlx_logging(false);
                (
                    "postgres",
                    Database::connect(o).await.unwrap(),
                    Some(admin),
                    db,
                )
            }
            None => match std::env::var("BENCH_SQLITE_FILE")
                .ok()
                .filter(|f| !f.is_empty())
            {
                // a SQLite file (WAL): a pool of connections, each waiting on a
                // locked database (sqlx's 5 s busy timeout)
                Some(file) => {
                    let mut o = ConnectOptions::new(format!("sqlite://{file}?mode=rwc"));
                    o.max_connections(pool_size).sqlx_logging(false);
                    let conn = Database::connect(o).await.unwrap();
                    conn.execute_unprepared("PRAGMA journal_mode = WAL")
                        .await
                        .unwrap();
                    ("sqlite", conn, None, file)
                }
                None => {
                    // one connection: each in-memory SQLite connection is its own database
                    let mut o = ConnectOptions::new("sqlite::memory:");
                    o.max_connections(1).sqlx_logging(false);
                    (
                        "sqlite",
                        Database::connect(o).await.unwrap(),
                        None,
                        String::new(),
                    )
                }
            },
        };

    let adapter = std::env::var("BENCH_ADAPTER").unwrap_or_else(|_| "seaorm-entities".into());
    let registry = Arc::new(match adapter.as_str() {
        "seaorm-entities" => Models::new()
            .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
            .model(describe::<task::Entity>("Task").belongs_to("item", task::Relation::Item))
            .registry()
            .unwrap(),
        _ => {
            let defs: Vec<Definition> = serde_json::from_value(w["definitions"].clone()).unwrap();
            Registry::new(defs).unwrap()
        }
    });
    let pool: Pool = match adapter.as_str() {
        "seaorm-entities" | "seaorm" => ormize::adapter::sea_orm::pool(conn.clone()),
        "diesel" => {
            diesel_pool(
                dialect,
                (admin.is_some() || !db.is_empty()).then_some(&db),
                pool_size as usize,
            )
            .await
        }
        other => panic!("unknown BENCH_ADAPTER {other}"),
    };
    let backend = pool.backend();
    for name in ["Item", "Task"] {
        let m = registry.model(name).unwrap();
        let stmt = m.entity.as_ref().unwrap().0.create_table(backend);
        pool.execute(backend.build_schema(&stmt)).await.unwrap();
    }
    let (items, per) = (
        w["items"].as_u64().unwrap(),
        w["tasksPerItem"].as_u64().unwrap(),
    );
    let item_m = registry.model("Item").unwrap();
    for i in 1..=items {
        let row = json!({ "label": format!("item-{i}") });
        let cols = to_columns(item_m, row.as_object().unwrap());
        let e = &item_m.entity.as_ref().unwrap().0;
        e.insert(&*pool, cols).await.unwrap();
    }
    let task_m = registry.model("Task").unwrap();
    for i in 1..=items {
        for j in 1..=per {
            let row = json!({ "name": format!("task-{i}-{j}"), "done": j % 2 == 0, "itemId": i });
            let cols = to_columns(task_m, row.as_object().unwrap());
            let e = &task_m.entity.as_ref().unwrap().0;
            e.insert(&*pool, cols).await.unwrap();
        }
    }

    let engine = match adapter.as_str() {
        "diesel" => Engine::with_pool(registry.clone(), pool.clone()),
        _ => Engine::new(registry.clone(), conn.clone()),
    };
    // read replicas: each holds the database the primary created (streamed)
    let replica_urls: Vec<String> = std::env::var("BENCH_PG_REPLICAS")
        .unwrap_or_default()
        .split(',')
        .filter(|r| !r.is_empty() && admin.is_some())
        .map(|r| format!("{r}/{db}"))
        .collect();
    let mut replicas: Vec<Pool> = Vec::new();
    for url in &replica_urls {
        replicas.push(match adapter.as_str() {
            "diesel" => diesel_replica(url, pool_size as usize),
            _ => {
                let mut o = ConnectOptions::new(url.clone());
                o.max_connections(pool_size).sqlx_logging(false);
                ormize::adapter::sea_orm::pool(Database::connect(o).await.unwrap())
            }
        });
    }
    let dialect = if replicas.is_empty() {
        dialect
    } else {
        "postgres+replicas"
    };
    let engine = engine.with_read_replicas(replicas);
    let schema = gqlize::try_build(&registry, &SchemaOptions::default()).unwrap();
    let exec = Arc::new(Executor::new(schema, Arc::new(engine)));
    // BENCH_ONLY=<name part> runs matching operations only; BENCH_SECONDS /
    // BENCH_WARMUP override the workload's (for profiling)
    let env_num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok());
    let only = std::env::var("BENCH_ONLY").unwrap_or_default();
    let warmup = env_num("BENCH_WARMUP").map_or(w["warmup"].as_u64().unwrap(), |v| v as u64);
    let seconds = env_num("BENCH_SECONDS").unwrap_or(w["seconds"].as_f64().unwrap());
    let concurrency = w["concurrency"].as_u64().unwrap();

    for q in w["queries"].as_array().unwrap() {
        if !q["name"].as_str().unwrap_or_default().contains(&only) {
            continue;
        }
        let query = q["query"].as_str().unwrap().to_string();
        reset_peak();
        let (before_mb, _) = memory();
        let first = run(&exec, &query).await;
        for _ in 0..warmup {
            run(&exec, &query).await;
        }
        // sequential: one request at a time
        let mut lat = Vec::new();
        let end = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < end {
            let t = Instant::now();
            run(&exec, &query).await;
            lat.push(t.elapsed().as_micros() as u64);
        }
        let seq = stats(lat, seconds, 0);
        // concurrent: `concurrency` requests in flight, on the runtime's workers
        let end = Instant::now() + Duration::from_secs_f64(seconds);
        let tasks: Vec<_> = (0..concurrency)
            .map(|_| {
                let (exec, query) = (exec.clone(), query.clone());
                tokio::spawn(async move {
                    // (a failed request counts as an error, not a completed one)
                    let (mut lat, mut errors, mut sample) = (Vec::new(), 0, None);
                    while Instant::now() < end {
                        let t = Instant::now();
                        let r = exec.execute(Request::new(&query)).await.into_json();
                        if let Some(e) = r.get("errors") {
                            errors += 1;
                            sample.get_or_insert_with(|| e[0]["message"].clone());
                            continue;
                        }
                        lat.push(t.elapsed().as_micros() as u64);
                    }
                    (lat, errors, sample)
                })
            })
            .collect();
        let (mut clat, mut errors, mut sample) = (Vec::new(), 0, None);
        for t in tasks {
            let (l, e, s) = t.await.unwrap();
            clat.extend(l);
            errors += e;
            sample = sample.or(s);
        }
        let mut conc = stats(clat, seconds, errors);
        let (after_mb, peak_mb) = memory();
        // (the kernel's high-water mark trails the RSS by a few pages)
        let mem = json!({ "before_mb": before_mb, "peak_mb": peak_mb.max(before_mb).max(after_mb), "after_mb": after_mb });
        // statements on replicas / on the primary, when reads are routed
        let routed = exec
            .engine
            .pool
            .as_any()
            .downcast_ref::<ormize::adapter::replicas::ReadReplicas>()
            .map(|r| json!({ "replica_reads": r.reads(), "primary": r.writes() }));
        if let Some(s) = sample {
            conc["sample"] = s;
        }
        println!(
            "{}",
            json!({ "impl": format!("gqlize-rs/{adapter}"), "dialect": dialect, "name": q["name"], "first": first, "seq": seq, "conc": conc, "mem": mem, "routed": routed })
        );
    }
    conn.close().await.ok();
    if let Some(admin) = admin {
        admin
            .execute_unprepared(&format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)"))
            .await
            .ok();
    }
}

/// ormize's Diesel adapter on the same database: SQLite in memory on one
/// connection (as SeaORM's and Sequelize's), or the Postgres database the
/// SeaORM side created.
#[cfg(feature = "diesel")]
#[cfg_attr(not(feature = "postgres"), allow(unused_variables))]
async fn diesel_pool(dialect: &str, db: Option<&String>, size: usize) -> Pool {
    use ormize::adapter::diesel::AsyncSqliteConnection;
    match (dialect, db) {
        #[cfg(feature = "postgres")]
        ("postgres", Some(db)) => {
            let url = format!("{}/{db}", std::env::var("BENCH_PG").unwrap());
            diesel_replica(&url, size)
        }
        // the SeaORM side's file (ormize's Diesel connect: foreign keys and a
        // 5 s busy timeout on each connection)
        ("sqlite", Some(file)) => ormize::adapter::diesel::connect::<AsyncSqliteConnection>(file)
            .await
            .unwrap(),
        _ => {
            use diesel_async::pooled_connection::deadpool::Pool as Deadpool;
            use diesel_async::pooled_connection::AsyncDieselConnectionManager;
            use ormize::adapter::diesel::manager_config;
            let manager = AsyncDieselConnectionManager::new_with_config(
                ":memory:",
                manager_config::<AsyncSqliteConnection>(),
            );
            let p = Deadpool::builder(manager).max_size(1).build().unwrap();
            ormize::adapter::diesel::pool(p)
        }
    }
}

/// A Diesel pool on a Postgres database (the primary's, or a read replica's).
#[cfg(all(feature = "diesel", feature = "postgres"))]
fn diesel_replica(url: &str, size: usize) -> Pool {
    use diesel_async::pooled_connection::deadpool::Pool as Deadpool;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use ormize::adapter::diesel::{manager_config, AsyncPgConnection};
    let manager =
        AsyncDieselConnectionManager::new_with_config(url, manager_config::<AsyncPgConnection>());
    let p = Deadpool::builder(manager).max_size(size).build().unwrap();
    ormize::adapter::diesel::pool(p)
}

#[cfg(not(all(feature = "diesel", feature = "postgres")))]
fn diesel_replica(_: &str, _: usize) -> Pool {
    panic!("BENCH_ADAPTER=diesel on Postgres needs --features diesel,postgres")
}

#[cfg(not(feature = "diesel"))]
async fn diesel_pool(_: &str, _: Option<&String>, _: usize) -> Pool {
    panic!("BENCH_ADAPTER=diesel needs --features diesel")
}
