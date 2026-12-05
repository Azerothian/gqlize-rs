//! gqlize's read cache (`options.cache`): finds and counts answered from the
//! store until a write through the model layer invalidates them; opted-out,
//! hooked and oversized reads always reach the database; `vary` partitions
//! entries by caller.

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::{Models, SchemaOptions};
use ormize::cache::{CacheOptions, HookPolicy, MemoryCacheStore};
use ormize::describe;
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};
use serde_json::{json, Value};

mod note {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub body: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod memo {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "memos")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub body: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod tag {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "tags")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub body: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

async fn setup(options: CacheOptions) -> (Executor, DatabaseConnection) {
    let models = Models::new()
        .cache(options)
        .model(describe::<note::Entity>("Note"))
        .model(describe::<memo::Entity>("Memo").cache_off())
        .model(describe::<tag::Entity>("Tag").hook("afterFind", |_| Ok(())));
    let registry = Arc::new(models.registry().unwrap());
    let mut db = ConnectOptions::new("sqlite::memory:");
    db.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(db).await.unwrap();
    for m in registry.models.values() {
        conn.execute(
            &m.entity
                .as_ref()
                .unwrap()
                .0
                .create_table(conn.get_database_backend().into()),
        )
        .await
        .unwrap();
    }
    for t in ["notes", "memos", "tags"] {
        conn.execute_unprepared(&format!("INSERT INTO {t} (body) VALUES ('a')"))
            .await
            .unwrap();
    }
    let schema = gqlize::build(&registry, &SchemaOptions::default());
    (
        Executor::new(schema, Arc::new(Engine::new(registry, conn.clone()))),
        conn,
    )
}

async fn total(exec: &Executor, model: &str, user: i64) -> Value {
    let q = format!("{{ models {{ {model} {{ total edges {{ node {{ body }} }} }} }} }}");
    let r = exec
        .execute(Request::new(&q).context(json!({ "user": user })))
        .await
        .to_json();
    r["data"]["models"][model]["total"].clone()
}

/// A write the model layer does not see.
async fn behind(conn: &DatabaseConnection, table: &str) {
    conn.execute_unprepared(&format!("INSERT INTO {table} (body) VALUES ('b')"))
        .await
        .unwrap();
}

#[tokio::test]
async fn reads_come_from_the_cache_until_a_write() {
    let store = Arc::new(MemoryCacheStore::new(100));
    let (exec, conn) = setup(CacheOptions::new(store.clone())).await;

    assert_eq!(total(&exec, "Note", 1).await, json!(1));
    behind(&conn, "notes").await;
    // cached: the write behind the model layer's back is not seen
    assert_eq!(total(&exec, "Note", 1).await, json!(1));
    assert!(!store.is_empty());
    // a write through the model layer invalidates
    let r = exec
        .execute(Request::new(
            r#"mutation { models { Note(create: [{ body: "c" }]) { body } } }"#,
        ))
        .await
        .to_json();
    assert_eq!(
        r,
        json!({ "data": { "models": { "Note": [{ "body": "c" }] } } })
    );
    assert_eq!(total(&exec, "Note", 1).await, json!(3));

    // a write elsewhere leaves this model's entries alone (its tags are
    // only the models it touches)
    behind(&conn, "notes").await;
    exec.execute(Request::new(
        r#"mutation { models { Memo(create: [{ body: "m" }]) { body } } }"#,
    ))
    .await;
    assert_eq!(total(&exec, "Note", 1).await, json!(3));
    exec.execute(Request::new(
        r#"mutation { models { Note(create: [{ body: "d" }]) { body } } }"#,
    ))
    .await;
    assert_eq!(total(&exec, "Note", 1).await, json!(5));
    conn.execute_unprepared("DELETE FROM notes WHERE body IN ('b', 'd')")
        .await
        .unwrap();
    exec.engine
        .registry
        .cache
        .as_ref()
        .unwrap()
        .invalidate(&["Note".to_string()])
        .await;
    assert_eq!(total(&exec, "Note", 1).await, json!(2));

    // `cache: false` and a model with find hooks always read through
    behind(&conn, "memos").await;
    assert_eq!(total(&exec, "Memo", 1).await, json!(3));
    behind(&conn, "memos").await;
    assert_eq!(total(&exec, "Memo", 1).await, json!(4));
    assert_eq!(total(&exec, "Tag", 1).await, json!(1));
    behind(&conn, "tags").await;
    assert_eq!(total(&exec, "Tag", 1).await, json!(2));

    // a host that writes behind the model layer invalidates by hand
    behind(&conn, "notes").await;
    assert_eq!(total(&exec, "Note", 1).await, json!(2));
    exec.engine
        .registry
        .cache
        .as_ref()
        .unwrap()
        .invalidate(&["Note".to_string()])
        .await;
    assert_eq!(total(&exec, "Note", 1).await, json!(3));
}

#[tokio::test]
async fn vary_hooks_and_size() {
    // `vary` partitions entries by caller; `hooks: cache` caches a hooked model
    let mut options = CacheOptions::new(Arc::new(MemoryCacheStore::new(100)));
    options.vary = Some(Arc::new(|ctx: &Value| ctx["user"].clone()));
    options.hooks = HookPolicy::Cache;
    let (exec, conn) = setup(options).await;
    assert_eq!(total(&exec, "Note", 1).await, json!(1));
    behind(&conn, "notes").await;
    assert_eq!(total(&exec, "Note", 1).await, json!(1));
    assert_eq!(total(&exec, "Note", 2).await, json!(2));
    assert_eq!(total(&exec, "Tag", 1).await, json!(1));
    behind(&conn, "tags").await;
    assert_eq!(total(&exec, "Tag", 1).await, json!(1));

    // a result over `max_entry_size` is returned but not kept (the rows
    // are; a one-digit count still fits)
    let mut options = CacheOptions::new(Arc::new(MemoryCacheStore::new(100)));
    options.max_entry_size = 1;
    let (exec, conn) = setup(options).await;
    let rows = |r: Value| {
        r["data"]["models"]["Note"]["edges"]
            .as_array()
            .map(|a| a.len())
    };
    let q = "{ models { Note { total edges { node { body } } } } }";
    assert_eq!(rows(exec.execute(Request::new(q)).await.to_json()), Some(1));
    behind(&conn, "notes").await;
    assert_eq!(rows(exec.execute(Request::new(q)).await.to_json()), Some(2));
}

/// Tags: a read depends on every model its filters reach; a write changes
/// every model its relationship verbs reach.
#[test]
fn tags_follow_relationships() {
    use ormize::cache::{read_tags, write_tags};
    use ormize::read::ListQuery;
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/conformance/fixtures/basic.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let registry =
        gqlize::Registry::new(serde_json::from_value(fixture["definitions"].clone()).unwrap())
            .unwrap();
    let q = |w: Value| ListQuery {
        where_: Some(w),
        ..Default::default()
    };
    assert_eq!(
        read_tags(&registry, "Item", &ListQuery::default()),
        vec!["Item"]
    );
    assert_eq!(
        read_tags(
            &registry,
            "Item",
            &q(json!({ "tasks": { "some": { "done": { "eq": true } } } }))
        ),
        vec!["Item", "Task"]
    );
    assert_eq!(
        read_tags(
            &registry,
            "Task",
            &q(json!({ "or": [{ "item": { "label": { "eq": "x" } } }] }))
        ),
        vec!["Item", "Task"]
    );
    // a key it cannot account for: everything
    assert_eq!(
        read_tags(&registry, "Task", &q(json!({ "mystery": 1 }))),
        vec!["Item", "Task"]
    );
    assert_eq!(write_tags(&registry, "Task"), vec!["Item", "Task"]);
}
