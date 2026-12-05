//! The executor's own options: it serves a schema under the options the
//! schema was built with, and a trusted caller can run writes a mutation
//! plugin handed off (`direct`).

use std::sync::{Arc, Mutex};

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::{Models, SchemaOptions};
use ormize::adapter::BoxFut;
use ormize::describe;
use ormize::plugin::{MutationCall, MutationPlugin};
use ormize::read::Row;
use ormize::OrmError;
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

/// Claims `Note` and records what it is handed (it writes nothing).
#[derive(Default)]
struct Recorder(Mutex<Vec<MutationCall>>);

impl MutationPlugin for Recorder {
    fn claims(&self, model: &str) -> bool {
        model == "Note"
    }

    fn mutate(&self, call: MutationCall) -> BoxFut<'static, Result<Vec<Row>, OrmError>> {
        self.0.lock().unwrap().push(call);
        Box::pin(async { Ok(vec![]) })
    }
}

async fn setup(plugin: Option<Arc<Recorder>>) -> (Arc<ormize::Registry>, DatabaseConnection) {
    let mut registry = Models::new()
        .model(describe::<note::Entity>("Note"))
        .registry()
        .unwrap();
    if let Some(p) = plugin {
        registry.plugins.mutation = Some(p);
    }
    let registry = Arc::new(registry);
    let mut db = ConnectOptions::new("sqlite::memory:");
    db.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(db).await.unwrap();
    let m = registry.model("Note").unwrap();
    conn.execute(
        &m.entity
            .as_ref()
            .unwrap()
            .0
            .create_table(conn.get_database_backend().into()),
    )
    .await
    .unwrap();
    conn.execute_unprepared("INSERT INTO notes (body) VALUES ('first')")
        .await
        .unwrap();
    (registry, conn)
}

async fn gql(exec: &Executor, req: Request) -> Value {
    exec.execute(req).await.to_json()
}

/// `Executor::new` runs the engine under the schema's own options: an engine
/// given none (or other ones) still serves the schema's codecs, CSV limits
/// and permission.
#[tokio::test]
async fn the_executor_serves_the_schemas_options() {
    let (registry, conn) = setup(None).await;
    let options = SchemaOptions {
        id: Some(Arc::new(gqlize::codec::RawIdCodec)),
        csv: Some(Default::default()),
        ..Default::default()
    };
    let schema = gqlize::try_build(&registry, &options).unwrap();
    // a plain engine, and one under contradicting options
    for engine in [
        Engine::new(registry.clone(), conn.clone()),
        Engine::new(registry.clone(), conn.clone()).with_options(&SchemaOptions::default()),
    ] {
        let exec = Executor::new(schema.clone(), Arc::new(engine));
        assert!(exec.engine.csv.is_some());
        assert_eq!(
            gql(
                &exec,
                Request::new("{ models { Note { csv edges { node { id body } } } } }")
            )
            .await,
            json!({ "data": { "models": { "Note": {
                "csv": "id,body\r\n1,first\r\n",
                "edges": [{ "node": { "id": "1", "body": "first" } }]
            } } } })
        );
    }

    // a materialized artifact carries the options it was loaded under
    let snapshot = gqlize::snapshot::snapshot_schema(&schema, &registry, None).unwrap();
    let loaded = gqlize::snapshot::materialize_schema(&snapshot, &registry, &options).unwrap();
    let exec = Executor::new(
        loaded,
        Arc::new(Engine::new(registry.clone(), conn.clone())),
    );
    assert_eq!(
        gql(
            &exec,
            Request::new("{ models { Note { edges { node { id } } } } }")
        )
        .await,
        json!({ "data": { "models": { "Note": { "edges": [{ "node": { "id": "1" } }] } } } })
    );
}

/// Requests hand writes to a claimed model to the mutation plugin; only a
/// request marked `direct` (or an engine built `with_direct`) writes them.
#[tokio::test]
async fn direct_writes_bypass_the_plugin_only_when_asked() {
    let recorder = Arc::new(Recorder::default());
    let (registry, conn) = setup(Some(recorder.clone())).await;
    let schema = gqlize::try_build(&registry, &SchemaOptions::default()).unwrap();
    let create = |body: &str| {
        format!(r#"mutation {{ models {{ Note(create: [{{ body: "{body}" }}]) {{ body }} }} }}"#)
    };
    let count = || async {
        let row = conn
            .query_one_raw(sea_orm::Statement::from_string(
                conn.get_database_backend(),
                "SELECT COUNT(*) AS n FROM notes",
            ))
            .await
            .unwrap()
            .unwrap();
        row.try_get::<i64>("", "n").unwrap()
    };

    // the default: the plugin takes the write, nothing reaches the table
    let exec = Executor::new(
        schema.clone(),
        Arc::new(Engine::new(registry.clone(), conn.clone())),
    );
    assert!(!exec.engine.direct);
    assert_eq!(
        gql(&exec, Request::new(create("handed off"))).await,
        json!({ "data": { "models": { "Note": [] } } })
    );
    assert_eq!(recorder.0.lock().unwrap().len(), 1);
    assert_eq!(
        recorder.0.lock().unwrap()[0].args.create,
        vec![json!({ "body": "handed off" })]
    );
    assert_eq!(count().await, 1);
    // `direct(false)` is the default spelled out
    gql(
        &exec,
        Request::new(create("still handed off")).direct(false),
    )
    .await;
    assert_eq!(recorder.0.lock().unwrap().len(), 2);
    assert_eq!(count().await, 1);

    // a direct request writes, and the plugin never hears of it
    assert_eq!(
        gql(&exec, Request::new(create("direct")).direct(true)).await,
        json!({ "data": { "models": { "Note": [{ "body": "direct" }] } } })
    );
    assert_eq!(recorder.0.lock().unwrap().len(), 2);
    assert_eq!(count().await, 2);

    // an engine built for the plugin's own executor writes by default, and a
    // request may still ask to hand off
    let worker = Executor::new(
        schema,
        Arc::new(Engine::new(registry.clone(), conn.clone()).with_direct(true)),
    );
    gql(&worker, Request::new(create("worker"))).await;
    assert_eq!(count().await, 3);
    gql(
        &worker,
        Request::new(create("from a worker, handed off")).direct(false),
    )
    .await;
    assert_eq!(recorder.0.lock().unwrap().len(), 3);
    assert_eq!(count().await, 3);
}
