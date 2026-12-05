//! Run a fixture's cases through gqlize-rs on SQLite and compare every
//! response with gqlize's golden one.

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::Models;
use ormize::read::to_columns;
use sea_orm::{ConnectOptions, ConnectionTrait, Database};
use serde_json::Value;

/// Replace ISO date strings with a marker (their values vary per run).
fn mask_dates(v: &Value) -> Value {
    match v {
        Value::String(s) if s.len() == 24 && s.ends_with('Z') && s.as_bytes()[10] == b'T' => {
            Value::String("<date>".into())
        }
        Value::Array(a) => Value::Array(a.iter().map(mask_dates).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), mask_dates(v))).collect())
        }
        other => other.clone(),
    }
}

/// Compare JSON; with `unordered`, arrays compare as multisets.
fn same(a: &Value, b: &Value, unordered: bool) -> bool {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                return false;
            }
            if !unordered {
                return x.iter().zip(y).all(|(p, q)| same(p, q, unordered));
            }
            let mut used = vec![false; y.len()];
            x.iter().all(|p| {
                match y
                    .iter()
                    .enumerate()
                    .position(|(i, q)| !used[i] && same(p, q, unordered))
                {
                    Some(i) => {
                        used[i] = true;
                        true
                    }
                    None => false,
                }
            })
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| same(v, w, unordered)))
        }
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

pub async fn run_fixture(fixture: &Value, golden: &Value, models: Models) {
    run_fixture_with(fixture, golden, models, super::options(fixture)).await
}

/// A database server to run a fixture on besides SQLite: `GQLIZE_PG_URL`
/// (`postgres://user:pass@host:port`) or `GQLIZE_MYSQL_URL`. Each fixture gets
/// a fresh database of its own, dropped afterwards.
pub fn server_url(dialect: &str) -> Option<String> {
    let var = match dialect {
        "postgres" => "GQLIZE_PG_URL",
        _ => "GQLIZE_MYSQL_URL",
    };
    std::env::var(var).ok().filter(|u| !u.is_empty())
}

/// [`run_fixture`] on `dialect`'s server, against `golden/<dialect>/`.
pub async fn run_fixture_on(dialect: &str, name: &str, fixture: &Value, models: Models) {
    let Some(url) = server_url(dialect) else {
        eprintln!("skipped: set GQLIZE_PG_URL / GQLIZE_MYSQL_URL to run on {dialect}");
        return;
    };
    let golden_path = super::dir()
        .join("golden")
        .join(dialect)
        .join(format!("{name}.json"));
    let golden: Value =
        serde_json::from_str(&std::fs::read_to_string(&golden_path).unwrap_or_else(|e| {
            panic!(
                "{}: {e} (regenerate with DIALECT={dialect})",
                golden_path.display()
            )
        }))
        .unwrap();
    let db = format!("gqlize_{name}_{}", std::process::id());
    let admin_url = if dialect == "postgres" {
        format!("{url}/postgres")
    } else {
        format!("{url}/mysql")
    };
    let admin = Database::connect(admin_url).await.expect("connect admin");
    let quote = |s: &str| {
        if dialect == "postgres" {
            format!("\"{s}\"")
        } else {
            format!("`{s}`")
        }
    };
    admin
        .execute_unprepared(&format!("CREATE DATABASE {}", quote(&db)))
        .await
        .expect("create database");
    let mut opts = ConnectOptions::new(format!("{url}/{db}"));
    opts.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(opts).await.expect("connect");
    // `GQLIZE_PG_REPLICAS` (comma-separated `postgres://...` servers streaming
    // from GQLIZE_PG_URL's): reads go to them (`Engine::with_read_replicas`)
    let mut replicas = Vec::new();
    if dialect == "postgres" {
        for r in std::env::var("GQLIZE_PG_REPLICAS")
            .unwrap_or_default()
            .split(',')
            .filter(|r| !r.is_empty())
        {
            let mut tries = 0;
            let c = loop {
                let mut o = ConnectOptions::new(format!("{r}/{db}"));
                o.max_connections(1).sqlx_logging(false);
                match Database::connect(o).await {
                    Ok(c) => break c,
                    // the database may not have reached the replica yet
                    Err(e) if tries < 50 => {
                        tries += 1;
                        let _ = e;
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    Err(e) => panic!("connect to replica {r}: {e}"),
                }
            };
            replicas.push(c);
        }
    }
    let replica_conns = replicas.clone();
    // run in a task of its own so a failing comparison (a panic) still drops
    // the database
    let (task_conn, fixture_owned, options) =
        (conn.clone(), fixture.clone(), super::options(fixture));
    let dialect_owned = dialect.to_string();
    let outcome = match tokio::spawn(async move {
        run_on(
            &dialect_owned,
            task_conn,
            &fixture_owned,
            &golden,
            models,
            options,
            replicas,
        )
        .await
    })
    .await
    {
        Ok(()) => Ok(()),
        Err(e) if e.is_panic() => Err(e.into_panic()),
        Err(e) => Err(Box::new(e.to_string()) as Box<dyn std::any::Any + Send>),
    };
    conn.close().await.ok();
    for r in replica_conns {
        r.close().await.ok();
    }
    let drop = if dialect == "postgres" {
        format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", quote(&db))
    } else {
        format!("DROP DATABASE IF EXISTS {}", quote(&db))
    };
    admin.execute_unprepared(&drop).await.ok();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// [`run_fixture`] with schema options of the test's own (`extend`).
pub async fn run_fixture_with(
    fixture: &Value,
    golden: &Value,
    models: Models,
    options: gqlize::SchemaOptions,
) {
    let mut opts = ConnectOptions::new("sqlite::memory:");
    opts.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(opts).await.expect("connect");
    run_on("sqlite", conn, fixture, golden, models, options, Vec::new()).await
}

async fn run_on(
    dialect: &str,
    conn: sea_orm::DatabaseConnection,
    fixture: &Value,
    golden: &Value,
    models: Models,
    options: gqlize::SchemaOptions,
    replicas: Vec<sea_orm::DatabaseConnection>,
) {
    let registry = Arc::new(models.registry().expect("registry"));
    let backend = conn.get_database_backend();
    let pool = ormize::adapter::sea_orm::pool(conn.clone());
    for m in registry.models.values() {
        let stmt = m
            .entity
            .as_ref()
            .expect("entity")
            .0
            .create_table(backend.into());
        conn.execute(&stmt).await.expect("create table");
    }
    // plain belongsToMany join tables (no model of their own)
    let mut joins = std::collections::BTreeMap::new();
    for m in registry.models.values() {
        for a in m.associations.values() {
            if let Some(j) = &a.join {
                if let Some(e) = &j.entity {
                    joins.insert(j.table.clone(), e.clone());
                }
            }
        }
    }
    for e in joins.values() {
        conn.execute(&e.0.create_table(backend.into()))
            .await
            .expect("create join table");
    }
    for seed in fixture["seed"].as_array().into_iter().flatten() {
        let m = registry
            .model(seed["model"].as_str().unwrap())
            .expect("seed model");
        for row in seed["rows"].as_array().unwrap() {
            let mut row = row.as_object().unwrap().clone();
            // Sequelize stamps timestamps on create; a raw insert must too
            if m.definition.options.timestamps {
                for ts in ["createdAt", "updatedAt"] {
                    if m.field(ts).is_some() && !row.contains_key(ts) {
                        row.insert(ts.into(), Value::from("2026-01-01T00:00:00.000Z"));
                    }
                }
            }
            let cols = to_columns(m, &row);
            m.entity
                .as_ref()
                .unwrap()
                .0
                .insert(&*pool, cols)
                .await
                .expect("seed insert");
        }
    }
    let ir = gqlize::build(&registry, &options);
    let mut engine = Engine::new(registry.clone(), conn).with_options(&options);
    if fixture["ormize"]["onScopeMiss"] == "throw" {
        engine.on_scope_miss = ormize::scope::ScopeMiss::Throw;
    }
    // reads on the replicas, the rest on `conn`: counted, to check the
    // replicas served reads
    let routed = (!replicas.is_empty()).then(|| {
        let r = ormize::adapter::replicas::ReadReplicas::new(
            engine.pool.clone(),
            replicas
                .into_iter()
                .map(ormize::adapter::sea_orm::pool)
                .collect(),
        );
        engine.pool = r.clone();
        r
    });
    let engine = Arc::new(engine);
    let schema = gqlize::exec::Executor::new(ir, engine);

    let mut failures = Vec::new();
    let mut pending_passed = Vec::new();
    let mut pending = 0;
    let cases = fixture["cases"].as_array().unwrap();
    for (case, expected) in cases.iter().zip(golden["cases"].as_array().unwrap()) {
        let name = case["name"].as_str().unwrap();
        // a documented deviation of gqlize itself on this dialect
        if case["dialects"].get(dialect).is_some() {
            continue;
        }
        let mut req = gqlize::exec::Request::new(case["query"].as_str().unwrap());
        if let Some(op) = case.get("operationName").and_then(|o| o.as_str()) {
            req = req.operation_name(op);
        }
        if let Some(Value::Object(vars)) = case.get("variables") {
            req = req.variables(vars.clone());
        }
        if let Some(ctx) = case.get("context") {
            req = req.context(ctx.clone());
        }
        if case.get("hideSuggestions") == Some(&Value::Bool(true)) {
            req = req.hide_suggestions(true);
        }
        if case.get("fragmentArguments") == Some(&Value::Bool(true)) {
            req = req.fragment_arguments(true);
        }
        let got = if case.get("incremental") == Some(&Value::Bool(true)) {
            match schema.execute_incrementally(req).await {
                gqlize::exec::IncrementalResult::Single(r) => r.to_json(),
                gqlize::exec::IncrementalResult::Incremental {
                    initial,
                    subsequent,
                } => serde_json::json!({ "initial": initial, "subsequent": subsequent }),
            }
        } else {
            schema.execute(req).await.to_json()
        };
        // graphql-js threw (the response gqlize's harness recorded): ours is
        // a request error with that message
        let got = match expected["response"].get("thrown") {
            Some(_) => match got.pointer("/errors/0/message") {
                Some(m) if got.get("data").is_none() => serde_json::json!({ "thrown": m }),
                _ => got,
            },
            None => got,
        };
        let unordered = case.get("compare").and_then(|c| c.as_str()) == Some("unordered")
            || case["compareOn"][dialect].as_str() == Some("unordered");
        let mask = case.get("compare").and_then(|c| c.as_str()) == Some("mask-dates");
        let (got, want) = if mask {
            (mask_dates(&got), mask_dates(&expected["response"]))
        } else {
            (got, expected["response"].clone())
        };
        let matches = same(&got, &want, unordered);
        if case.get("pending").is_some() {
            // a known gap: must still differ, so the marker can't go stale
            if matches {
                pending_passed.push(name.to_string());
            } else {
                pending += 1;
            }
            continue;
        }
        if !matches {
            failures.push(format!("case `{name}`:\n  ours:   {got}\n  gqlize: {want}"));
        }
    }
    if pending > 0 {
        eprintln!("{pending} pending case(s) still differ, as recorded");
    }
    if let Some(r) = &routed {
        eprintln!(
            "replicas: {} reads, primary: {} statements",
            r.reads(),
            r.writes()
        );
        // a fixture with a query that reads data must read it on a replica
        let reads_data = cases
            .iter()
            .zip(golden["cases"].as_array().unwrap())
            .any(|(c, e)| {
                let q = c["query"].as_str().unwrap_or("").trim_start();
                !q.starts_with("mutation")
                    && !q.starts_with("subscription")
                    && e["response"].get("errors").is_none()
                    && e["response"]["data"]["models"].is_object()
            });
        assert!(!reads_data || r.reads() > 0, "no read reached a replica");
    }
    assert!(
        pending_passed.is_empty(),
        "pending case(s) now match; drop their marker: {pending_passed:?}"
    );
    assert!(
        failures.is_empty(),
        "{} case(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
