//! Nested creates into a NOT NULL foreign key through GraphQL: a location's
//! documents (`location_id` NOT NULL, as in a SeaORM entity whose key is not
//! an `Option`) created under a Location create and a Location update, and
//! a Document created with its location (belongsTo). ormize writes each
//! child with its parent's key; it used to insert the child without it and
//! fail `notNull Violation: Document.locationId cannot be null`. Runs on
//! SQLite always, and on Postgres with `GQLIZE_PG_URL` (a server whose role
//! may create databases).

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::SchemaOptions;
use ormize::{describe, Models, Registry};
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, Statement};
use serde_json::{json, Value};

mod location {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "locations")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub address: String,
        #[sea_orm(has_many)]
        pub documents: HasMany<super::document::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod document {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "documents")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub location_id: i32,
        pub name: String,
        #[sea_orm(belongs_to, from = "location_id", to = "id", on_delete = "Cascade")]
        pub location: HasOne<super::location::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

fn registry() -> Registry {
    Models::new()
        .model(
            describe::<location::Entity>("Location")
                .has_many("documents", location::Relation::Document),
        )
        .model(
            describe::<document::Entity>("Document")
                .belongs_to("location", document::Relation::Location),
        )
        .registry()
        .expect("registry")
}

async fn gql(exec: &Executor, query: &str) -> Value {
    let r = exec.execute(Request::new(query)).await.to_json();
    assert_eq!(r["errors"], Value::Null, "{query}: {r}");
    r
}

/// `(document name, its location's address)` for every stored document.
async fn stored(conn: &DatabaseConnection) -> Vec<Value> {
    let rows = conn
        .query_all_raw(Statement::from_string(
            conn.get_database_backend(),
            "SELECT d.name, l.address FROM documents d \
             JOIN locations l ON l.id = d.location_id ORDER BY d.id",
        ))
        .await
        .unwrap();
    rows.iter()
        .map(|r| {
            json!([
                r.try_get::<String>("", "name").unwrap(),
                r.try_get::<String>("", "address").unwrap()
            ])
        })
        .collect()
}

async fn count(conn: &DatabaseConnection, table: &str) -> i64 {
    let r = conn
        .query_one_raw(Statement::from_string(
            conn.get_database_backend(),
            format!("SELECT count(*) AS n FROM {table}"),
        ))
        .await
        .unwrap()
        .unwrap();
    r.try_get::<i64>("", "n")
        .or_else(|_| r.try_get::<i32>("", "n").map(i64::from))
        .unwrap()
}

async fn scenario(conn: DatabaseConnection) {
    let registry = Arc::new(registry());
    let backend = ormize::adapter::sea_orm::pool(conn.clone()).backend();
    for model in ["Location", "Document"] {
        let t = registry.models[model]
            .entity
            .as_ref()
            .unwrap()
            .0
            .try_create_table(backend)
            .unwrap();
        conn.execute(&t).await.unwrap();
    }
    let exec = Executor::new(
        gqlize::build(&registry, &SchemaOptions::default()),
        Arc::new(Engine::new(registry.clone(), conn.clone())),
    );

    // under a create
    let r = gql(
        &exec,
        r#"mutation { models { Location(create: [{ address: "1 Queen St", documents: { create: [{ name: "a.jpg" }, { name: "b.jpg" }] } }]) { address documents { edges { node { name } } } } } }"#,
    )
    .await;
    let made = &r["data"]["models"]["Location"][0];
    assert_eq!(made["address"], "1 Queen St", "{r}");
    assert_eq!(
        made["documents"]["edges"].as_array().map(Vec::len),
        Some(2),
        "{r}"
    );
    // under an update
    gql(
        &exec,
        r#"mutation { models { Location(update: [{ where: { address: { eq: "1 Queen St" } }, input: { documents: { create: [{ name: "c.jpg" }] } } }]) { address } } }"#,
    )
    .await;
    // a belongsTo create: the location first, the document on it
    gql(
        &exec,
        r#"mutation { models { Document(create: [{ name: "d.jpg", location: { create: { address: "2 King St" } } }]) { name } } }"#,
    )
    .await;
    assert_eq!(
        stored(&conn).await,
        vec![
            json!(["a.jpg", "1 Queen St"]),
            json!(["b.jpg", "1 Queen St"]),
            json!(["c.jpg", "1 Queen St"]),
            json!(["d.jpg", "2 King St"]),
        ]
    );
    assert_eq!(count(&conn, "locations").await, 2);
    assert_eq!(count(&conn, "documents").await, 4);
}

#[tokio::test]
async fn nested_creates_on_sqlite() {
    let mut opts = ConnectOptions::new("sqlite::memory:");
    opts.max_connections(1).sqlx_logging(false);
    scenario(Database::connect(opts).await.unwrap()).await;
}

#[tokio::test]
async fn nested_creates_on_postgres() {
    let Some(url) = std::env::var("GQLIZE_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("skipped: set GQLIZE_PG_URL to run the Postgres nested create test");
        return;
    };
    let db = format!("gqlize_nested_{}", std::process::id());
    let admin = Database::connect(format!("{url}/postgres")).await.unwrap();
    admin
        .execute_unprepared(&format!("CREATE DATABASE \"{db}\""))
        .await
        .unwrap();
    let mut opts = ConnectOptions::new(format!("{url}/{db}"));
    opts.max_connections(2).sqlx_logging(false);
    let conn = Database::connect(opts).await.unwrap();
    let outcome = tokio::spawn(scenario(conn.clone())).await;
    conn.close().await.ok();
    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)"))
        .await
        .ok();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
