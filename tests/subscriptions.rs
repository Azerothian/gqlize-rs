//! gqlize's `options.root`: a `Subscription` root (graphql-js `subscribe`:
//! one root field, its source stream, each event executed into a response)
//! and extra types.

use std::sync::Arc;

use futures_util::StreamExt;
use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::schema::{json_object_type, SubscriptionField};
use gqlize::{ExtendField, Models, SchemaOptions};
use ormize::describe;
use sea_orm::{ConnectOptions, Database};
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

fn options() -> SchemaOptions {
    let mut o = SchemaOptions {
        description: Some("Notes, live".into()),
        ..Default::default()
    };
    o.directives.push(gqlize::ir::DirectiveDef {
        name: "audit".into(),
        description: Some("Marks a field for the audit log".into()),
        locations: vec!["FIELD".into(), "QUERY".into()],
        args: vec![gqlize::ir::InputValue::new(
            "level",
            gqlize::ir::TypeRef::named("Level"),
        )],
        repeatable: true,
    });
    o.types.push(gqlize::ir::TypeDef::Enum {
        name: "Level".into(),
        description: None,
        values: ["LOW", "HIGH"]
            .iter()
            .map(|v| gqlize::ir::EnumValue {
                name: v.to_string(),
                description: None,
                deprecation: None,
                value: None,
            })
            .collect(),
    });
    o.types.push(json_object_type(
        "Tick",
        &[("n", "Int!"), ("label", "String")],
    ));
    o.extend_query.insert(
        "lastTick".into(),
        ExtendField::new("Tick", |_| async { Ok(json!({ "n": 0, "label": "zero" })) }),
    );
    o.extend_subscription.insert(
        "ticks".into(),
        SubscriptionField::new("Tick!", |c| async move {
            let to = c.args["to"].as_i64().unwrap_or(0);
            let events =
                (1..=to).map(|n| Ok(json!({ "ticks": { "n": n, "label": format!("t{n}") } })));
            Ok(futures_util::stream::iter(events).boxed())
        })
        .arg("to", "Int!"),
    );
    o.extend_subscription.insert(
        "noteAdded".into(),
        SubscriptionField::new("Note", |_| async move {
            let events = vec![
                Ok(json!({ "noteAdded": { "id": 7, "body": "hello" } })),
                Err("feed closed".to_string()),
            ];
            Ok(futures_util::stream::iter(events).boxed())
        }),
    );
    o
}

async fn executor() -> Executor {
    let registry = Arc::new(
        Models::new()
            .model(describe::<note::Entity>("Note"))
            .registry()
            .unwrap(),
    );
    let mut db = ConnectOptions::new("sqlite::memory:");
    db.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(db).await.unwrap();
    let schema = gqlize::try_build(&registry, &options()).unwrap();
    Executor::new(schema, Arc::new(Engine::new(registry, conn)))
}

async fn collect(exec: &Executor, q: &str) -> Vec<Value> {
    match exec.subscribe(Request::new(q)).await {
        Ok(s) => s.map(|r| r.to_json()).collect().await,
        Err(r) => vec![json!({ "refused": r.to_json() })],
    }
}

#[tokio::test]
async fn subscriptions_stream_events() {
    let exec = executor().await;
    let sdl = exec.schema.sdl();
    assert!(sdl.starts_with("\"\"\"Notes, live\"\"\"\nschema {\n  query: RootQuery\n  mutation: Mutation\n  subscription: Subscription\n}\n\n\"\"\"Marks a field"), "{sdl}");
    assert!(sdl.contains("\"\"\"Marks a field for the audit log\"\"\"\ndirective @audit(level: Level) repeatable on FIELD | QUERY\n\nenum Level {\n  LOW\n  HIGH\n}\n\ntype Tick {"), "{sdl}");
    // a custom directive validates and is otherwise inert, as in graphql-js
    let r = exec
        .execute(Request::new(
            "query @audit(level: HIGH) { lastTick @audit { n } }",
        ))
        .await
        .to_json();
    assert_eq!(r, json!({ "data": { "lastTick": { "n": 0 } } }));
    let r = exec
        .execute(Request::new("{ lastTick @audit(level: NOPE) { n } }"))
        .await
        .to_json();
    assert_eq!(
        r["errors"][0]["message"],
        json!("Value \"NOPE\" does not exist in \"Level\" enum.")
    );
    let r = exec
        .execute(Request::new("{ lastTick { n @nope } }"))
        .await
        .to_json();
    assert_eq!(
        r["errors"][0]["message"],
        json!("Unknown directive \"@nope\".")
    );
    // an artifact leaves `options.root` and the subscription root out; they
    // come back from the options at load
    let registry = &exec.engine.registry;
    let snap = gqlize::snapshot::snapshot_schema(&exec.schema, registry, None).unwrap();
    assert!(!serde_json::to_string(&snap).unwrap().contains("ticks"));
    let back = gqlize::snapshot::materialize_schema(
        &serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap(),
        registry,
        &options(),
    )
    .unwrap();
    assert_eq!(back.sdl(), sdl);
    assert!(
        sdl.contains("type Subscription {\n  ticks(to: Int!): Tick!\n  noteAdded: Note\n}"),
        "{sdl}"
    );

    let intro = exec
        .execute(Request::new(
            "{ __schema { description subscriptionType { name fields { name } } } }",
        ))
        .await
        .to_json();
    assert_eq!(
        intro,
        json!({ "data": { "__schema": { "description": "Notes, live", "subscriptionType": { "name": "Subscription", "fields": [{ "name": "ticks" }, { "name": "noteAdded" }] } } } })
    );

    assert_eq!(
        collect(&exec, "subscription { ticks(to: 2) { n label } }").await,
        vec![
            json!({ "data": { "ticks": { "n": 1, "label": "t1" } } }),
            json!({ "data": { "ticks": { "n": 2, "label": "t2" } } }),
        ]
    );
    // a model row in an event resolves like any other (global ids included);
    // a source error is reported and the stream goes on to its end
    assert_eq!(
        collect(&exec, "subscription { noteAdded { id body } }").await,
        vec![
            json!({ "data": { "noteAdded": { "id": "Tm90ZTo3", "body": "hello" } } }),
            json!({ "errors": [{ "message": "feed closed" }] }),
        ]
    );
    // a query through `subscribe` is its one response; extra types resolve
    assert_eq!(
        collect(&exec, "{ lastTick { n label } }").await,
        vec![json!({ "data": { "lastTick": { "n": 0, "label": "zero" } } })]
    );
}

#[tokio::test]
async fn single_field_subscriptions() {
    let exec = executor().await;
    let r = collect(
        &exec,
        "subscription S { ticks(to: 1) { n } noteAdded { id } }",
    )
    .await;
    assert_eq!(
        r[0]["refused"]["errors"][0]["message"],
        json!("Subscription \"S\" must select only one top level field.")
    );
    let r = collect(&exec, "subscription { __typename }").await;
    assert_eq!(
        r[0]["refused"]["errors"][0]["message"],
        json!("Anonymous Subscription must not select an introspection top level field.")
    );
    let r = collect(
        &exec,
        "subscription { ticks(to: 1) @include(if: true) { n } }",
    )
    .await;
    assert_eq!(
        r[0]["refused"]["errors"][0]["message"],
        json!("Anonymous Subscription must not use `@skip` or `@include` directives in the top level selection.")
    );
}

/// `options.root.query`: the caller's own query root replaces the generated one.
#[tokio::test]
async fn replaced_query_root() {
    use gqlize::ir::{Field, TypeDef, TypeRef};
    use gqlize::schema::Resolve;
    let ping = ExtendField::new("String", |_| async { Ok(json!("pong")) });
    let o = SchemaOptions {
        root_query: Some(TypeDef::Object {
            name: "Query".into(),
            description: None,
            interfaces: vec![],
            fields: vec![Field {
                name: "ping".into(),
                description: None,
                args: vec![],
                ty: TypeRef::named("String"),
                deprecation: None,
                resolve: Resolve::Extend(ping.resolve.clone()),
            }],
        }),
        ..Default::default()
    };
    let registry = Arc::new(
        Models::new()
            .model(describe::<note::Entity>("Note"))
            .registry()
            .unwrap(),
    );
    let schema = gqlize::try_build(&registry, &o).unwrap();
    assert!(
        schema.sdl().starts_with("type Query {\n  ping: String\n}"),
        "{}",
        schema.sdl()
    );
    let snap = gqlize::snapshot::snapshot_schema(&schema, &registry, None).unwrap();
    let back = gqlize::snapshot::materialize_schema(&snap, &registry, &o).unwrap();
    assert_eq!(back.sdl(), schema.sdl());
    let conn = Database::connect("sqlite::memory:").await.unwrap();
    let exec = Executor::new(schema, Arc::new(Engine::new(registry, conn)));
    assert_eq!(
        exec.execute(Request::new("{ ping }")).await.to_json(),
        json!({ "data": { "ping": "pong" } })
    );
}
