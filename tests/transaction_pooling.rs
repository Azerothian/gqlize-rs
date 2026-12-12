//! gqlize over ormize's transaction-pooling wrapper (for PgBouncer /
//! Supavisor in transaction mode without prepared statement support): an
//! engine from `Engine::with_pool` on a SeaORM pool wrapped in
//! `ormize::adapter::transaction_pooling`, with models from SeaORM entities.
//! Reads, nested creates, updates and deletes go through the wrapper (each
//! statement outside a transaction in one of its own, SeaORM entity queries
//! included). Runs on SQLite always, and on Postgres with `GQLIZE_PG_URL`
//! through `adapter::sea_orm::connect_for_transaction_pooling` (no statement
//! cache); a real pooler is ormize's to test (its tests/transaction_pooling.rs).

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::SchemaOptions;
use ormize::adapter::Pool;
use ormize::{describe, Models, Registry};
use sea_orm::{ConnectOptions, ConnectionTrait, Database};
use serde_json::{json, Value};

mod author {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "authors")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        #[sea_orm(has_many)]
        pub posts: HasMany<super::post::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod post {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub author_id: i32,
        pub title: String,
        #[sea_orm(belongs_to, from = "author_id", to = "id", on_delete = "Cascade")]
        pub author: HasOne<super::author::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

fn registry() -> Registry {
    Models::new()
        .model(describe::<author::Entity>("Author").has_many("posts", author::Relation::Post))
        .model(describe::<post::Entity>("Post").belongs_to("author", post::Relation::Author))
        .registry()
        .expect("registry")
}

async fn gql(exec: &Executor, query: &str) -> Value {
    let r = exec.execute(Request::new(query)).await.to_json();
    assert_eq!(r["errors"], Value::Null, "{query}: {r}");
    r["data"]["models"].clone()
}

/// `pool` is already wrapped for transaction pooling.
async fn scenario(pool: Pool) {
    let registry = Arc::new(registry());
    let backend = pool.backend();
    for model in ["Author", "Post"] {
        let t = registry.models[model]
            .entity
            .as_ref()
            .unwrap()
            .0
            .try_create_table(backend)
            .unwrap();
        pool.execute(backend.build_schema(&t)).await.unwrap();
    }
    let exec = Executor::new(
        gqlize::build(&registry, &SchemaOptions::default()),
        Arc::new(Engine::with_pool(registry.clone(), pool)),
    );

    let made = gql(
        &exec,
        r#"mutation { models { Author(create: [{ name: "Ann", posts: { create: [{ title: "one" }, { title: "two" }] } }]) { name posts { edges { node { title } } } } } }"#,
    )
    .await;
    assert_eq!(
        made,
        json!({ "Author": [{ "name": "Ann", "posts": { "edges": [
            { "node": { "title": "one" } }, { "node": { "title": "two" } }
        ] } }] })
    );
    gql(
        &exec,
        r#"mutation { models { Post(update: [{ where: { title: { eq: "two" } }, input: { title: "2" } }]) { title } } }"#,
    )
    .await;
    gql(
        &exec,
        r#"mutation { models { Post(delete: [{ title: { eq: "one" } }]) { title } } }"#,
    )
    .await;
    let read = gql(
        &exec,
        "{ models { Author { edges { node { name posts { edges { node { title author { name } } } } } } } } }",
    )
    .await;
    assert_eq!(
        read,
        json!({ "Author": { "edges": [{ "node": { "name": "Ann", "posts": { "edges": [
            { "node": { "title": "2", "author": { "name": "Ann" } } }
        ] } } }] } })
    );
}

#[tokio::test]
async fn through_the_wrapper_on_sqlite() {
    let mut opts = ConnectOptions::new("sqlite::memory:");
    opts.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(opts).await.unwrap();
    scenario(ormize::adapter::transaction_pooling(
        ormize::adapter::sea_orm::pool(conn),
    ))
    .await;
}

#[tokio::test]
async fn through_the_wrapper_on_postgres() {
    let Some(url) = std::env::var("GQLIZE_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("skipped: set GQLIZE_PG_URL to run the Postgres transaction pooling test");
        return;
    };
    let db = format!("gqlize_txpool_{}", std::process::id());
    let admin = Database::connect(format!("{url}/postgres")).await.unwrap();
    admin
        .execute_unprepared(&format!("CREATE DATABASE \"{db}\""))
        .await
        .unwrap();
    let mut opts = ConnectOptions::new(format!("{url}/{db}"));
    opts.max_connections(2).sqlx_logging(false);
    let pool = ormize::adapter::sea_orm::connect_for_transaction_pooling(opts)
        .await
        .unwrap();
    let outcome = tokio::spawn(scenario(pool)).await;
    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)"))
        .await
        .ok();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
