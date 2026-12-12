//! Date, time, uuid and JSON columns through GraphQL: created from a SeaORM
//! entity whose timestamps are `TimeDateTimeWithTimeZone` (`timestamptz`), and
//! filtered with every comparison operator. ormize binds each filter value
//! as its column's type; as text, Postgres refused the comparison
//! (`operator does not exist: timestamp with time zone < text`). Runs on
//! SQLite always, and on Postgres with `GQLIZE_PG_URL` (a server whose role
//! may create databases; the session runs in a non-UTC time zone).

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::SchemaOptions;
use ormize::Registry;
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};
use serde_json::{json, Value};

mod booking {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "bookings")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
        pub starts_at: TimeDateTimeWithTimeZone,
        pub noted_at: Option<TimeDateTime>,
        pub day: Option<TimeDate>,
        pub at: Option<TimeTime>,
        pub ref_id: Option<Uuid>,
        #[sea_orm(column_type = "JsonBinary")]
        pub meta: Option<Json>,
        pub created_at: TimeDateTimeWithTimeZone,
        pub updated_at: TimeDateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

fn registry() -> Registry {
    ormize::Models::new()
        .model(ormize::describe::<booking::Entity>("Booking"))
        .registry()
        .expect("registry")
}

async fn gql(exec: &Executor, query: &str) -> Value {
    exec.execute(Request::new(query)).await.to_json()
}

async fn labels(exec: &Executor, where_: &str) -> Value {
    let r = gql(
        exec,
        &format!("{{ models {{ Booking(where: {where_}, orderBy: [idASC]) {{ edges {{ node {{ label }} }} }} }} }}"),
    )
    .await;
    assert_eq!(r["errors"], Value::Null, "where {where_}: {r}");
    Value::Array(
        r["data"]["models"]["Booking"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["node"]["label"].clone())
            .collect(),
    )
}

const A: &str = "7f1c2b9e-3a4d-4e5f-8a6b-1c2d3e4f5a6b";

async fn scenario(conn: DatabaseConnection, postgres: bool) {
    let registry = Arc::new(registry());
    let backend = ormize::adapter::sea_orm::pool(conn.clone()).backend();
    let t = registry.models["Booking"]
        .entity
        .as_ref()
        .unwrap()
        .0
        .try_create_table(backend)
        .unwrap();
    conn.execute(&t).await.unwrap();
    let exec = Executor::new(
        gqlize::build(&registry, &SchemaOptions::default()),
        Arc::new(Engine::new(registry.clone(), conn.clone())),
    );

    let created = gql(
        &exec,
        &format!(
            r#"mutation {{ models {{ Booking(create: [
                {{ label: "a", startsAt: "2024-03-01T10:00:00+10:00", notedAt: "2024-03-01 01:00:00", day: "2024-03-01", at: "09:30:00", refId: "{A}", meta: {{ k: 1 }} }},
                {{ label: "b", startsAt: "2024-03-02T00:00:00.000Z", notedAt: "2024-03-02T01:00:00Z", day: "2024-03-02", at: "18:45:10", meta: {{ k: 2 }} }},
                {{ label: "c", startsAt: "2024-03-03T00:00:00Z" }}
            ]) {{ label startsAt notedAt day at refId createdAt }} }} }}"#
        ),
    )
    .await;
    assert_eq!(created["errors"], Value::Null, "{created}");
    let rows = &created["data"]["models"]["Booking"];
    assert_eq!(rows[0]["startsAt"], json!("2024-03-01T00:00:00.000Z"));
    assert_eq!(rows[0]["notedAt"], json!("2024-03-01T01:00:00.000Z"));
    assert_eq!(rows[0]["day"], json!("2024-03-01"));
    assert_eq!(rows[0]["at"], json!("09:30:00"));
    assert_eq!(rows[0]["refId"], json!(A));
    assert!(rows[0]["createdAt"].is_string(), "{rows}");

    let updated = gql(
        &exec,
        r#"mutation { models { Booking(update: [{ where: { label: { eq: "c" } }, input: { startsAt: "2024-03-03T12:00:00+02:00", day: "2024-03-03", at: "07:00:00" } }]) { label startsAt } } }"#,
    )
    .await;
    assert_eq!(updated["errors"], Value::Null, "{updated}");
    assert_eq!(
        updated["data"]["models"]["Booking"][0]["startsAt"],
        json!("2024-03-03T10:00:00.000Z")
    );

    // startsAt: a 03-01 00:00Z, b 03-02 00:00Z, c 03-03 10:00Z
    let ref_eq = format!(r#"{{ refId: {{ eq: "{A}" }} }}"#);
    for (where_, want) in [
        (
            r#"{ startsAt: { lt: "2024-03-02T00:00:00.000Z" } }"#,
            json!(["a"]),
        ),
        (
            r#"{ startsAt: { lte: "2024-03-02T10:00:00+10:00" } }"#,
            json!(["a", "b"]),
        ),
        (
            r#"{ startsAt: { gt: "2024-03-01T00:00:00Z" } }"#,
            json!(["b", "c"]),
        ),
        (
            r#"{ startsAt: { gte: "2024-03-03T10:00:00Z" } }"#,
            json!(["c"]),
        ),
        (
            r#"{ startsAt: { eq: "2024-03-01T10:00:00+10:00" } }"#,
            json!(["a"]),
        ),
        (
            r#"{ startsAt: { ne: "2024-03-01T00:00:00Z" } }"#,
            json!(["b", "c"]),
        ),
        (
            r#"{ startsAt: { between: ["2024-03-01T12:00:00Z", "2024-03-03T10:00:00Z"] } }"#,
            json!(["b", "c"]),
        ),
        (
            r#"{ startsAt: { notBetween: ["2024-03-01T12:00:00Z", "2024-03-03T09:00:00Z"] } }"#,
            json!(["a", "c"]),
        ),
        (
            r#"{ startsAt: { in: ["2024-03-01T00:00:00Z", "2024-03-03T20:00:00+10:00"] } }"#,
            json!(["a", "c"]),
        ),
        (
            r#"{ startsAt: { notIn: ["2024-03-01T00:00:00Z"] } }"#,
            json!(["b", "c"]),
        ),
        (
            r#"{ notedAt: { gte: "2024-03-02T01:00:00Z" } }"#,
            json!(["b"]),
        ),
        (r#"{ day: { lt: "2024-03-02" } }"#, json!(["a"])),
        (
            r#"{ day: { between: ["2024-03-02", "2024-03-03"] } }"#,
            json!(["b", "c"]),
        ),
        (r#"{ at: { gte: "09:30:00" } }"#, json!(["a", "b"])),
        (
            r#"{ at: { in: ["07:00:00", "18:45:10"] } }"#,
            json!(["b", "c"]),
        ),
        (ref_eq.as_str(), json!(["a"])),
        (r#"{ meta: { eq: { k: 2 } } }"#, json!(["b"])),
    ] {
        assert_eq!(labels(&exec, where_).await, want, "where {where_}");
    }

    if postgres {
        // a value that is not a date: the database's error, not a panic
        let r = gql(
            &exec,
            r#"{ models { Booking(where: { startsAt: { lt: "soon" } }) { total } } }"#,
        )
        .await;
        assert!(r["errors"][0]["message"].is_string(), "{r}");
    }
}

#[tokio::test]
async fn dates_on_sqlite() {
    let mut opts = ConnectOptions::new("sqlite::memory:");
    opts.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(opts).await.unwrap();
    scenario(conn, false).await;
}

#[tokio::test]
async fn dates_on_postgres() {
    let Some(url) = std::env::var("GQLIZE_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("skipped: set GQLIZE_PG_URL to run the Postgres date test");
        return;
    };
    let db = format!("gqlize_dates_{}", std::process::id());
    let admin = Database::connect(format!("{url}/postgres")).await.unwrap();
    admin
        .execute_unprepared(&format!("CREATE DATABASE \"{db}\""))
        .await
        .unwrap();
    let mut opts = ConnectOptions::new(format!(
        "{url}/{db}?options=-c%20TimeZone%3DAustralia%2FBrisbane"
    ));
    opts.max_connections(2).sqlx_logging(false);
    let conn = Database::connect(opts).await.unwrap();
    let outcome = tokio::spawn(scenario(conn.clone(), true)).await;
    conn.close().await.ok();
    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)"))
        .await
        .ok();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
