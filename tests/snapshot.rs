//! Schema artifacts: build one, load it back, and catch it going stale
//! (gqlize `buildArtifact` / `loadSchema` / `gqlize check`).

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::snapshot::{self, BuildArtifactOptions, FingerprintOptions, LoadOptions, OnMismatch};
use gqlize::{ExtendField, Models, SchemaOptions};
use ormize::describe;
use sea_orm::{ConnectOptions, ConnectionTrait, Database};
use serde_json::json;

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
    let mut o = SchemaOptions::default();
    o.extend_query.insert(
        "hello".into(),
        ExtendField::new("String", |_| async { Ok(json!("hi")) }),
    );
    o
}

fn dir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("gqlize-snapshot-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn artifacts_load_and_go_stale() {
    let d = dir();
    let out = d.join("schema.json");
    let sdl = d.join("schema.graphql");
    let models = || Models::new().model(describe::<note::Entity>("Note"));
    let registry = Arc::new(models().registry().unwrap());
    let built = snapshot::build_artifact(
        &registry,
        &options(),
        &out,
        &BuildArtifactOptions {
            sdl: Some(sdl.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(built.type_count > 0 && built.field_count > 0);
    let live = gqlize::build(&registry, &options());
    assert_eq!(std::fs::read_to_string(&sdl).unwrap(), live.sdl());

    // fresh: loads, and answers like a live build (extend re-attached)
    let loaded =
        snapshot::load_schema(&out, &registry, &options(), &LoadOptions::default()).unwrap();
    assert_eq!(loaded.sdl(), live.sdl());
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
    conn.execute_unprepared("INSERT INTO notes (body) VALUES ('a')")
        .await
        .unwrap();
    let exec = Executor::new(loaded, Arc::new(Engine::new(registry.clone(), conn)));
    let r = exec
        .execute(Request::new(
            "{ hello models { Note { total edges { node { id body } } } } }",
        ))
        .await
        .to_json();
    assert_eq!(
        r,
        json!({ "data": { "hello": "hi", "models": { "Note": { "total": 1, "edges": [{ "node": { "id": "Tm90ZTox", "body": "a" } }] } } } })
    );
    let report = snapshot::check(
        &out,
        &registry,
        &options(),
        &FingerprintOptions::default(),
        true,
    )
    .unwrap();
    assert!(report.is_clean(), "{report:?}");

    // a model edit: the models bucket moves
    let edited = models().registry().unwrap();
    let mut edited = edited;
    edited.models.get_mut("Note").unwrap().definition.comment = Some("Notes".into());
    let err =
        snapshot::load_schema(&out, &edited, &options(), &LoadOptions::default()).unwrap_err();
    assert!(err.contains("stale") && err.contains("models"), "{err}");
    // rebuild falls back to a live build; warn loads the old one
    let rebuilt = snapshot::load_schema(
        &out,
        &edited,
        &options(),
        &LoadOptions {
            on_mismatch: OnMismatch::Rebuild,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rebuilt.sdl(), gqlize::build(&edited, &options()).sdl());
    let warned = snapshot::load_schema(
        &out,
        &edited,
        &options(),
        &LoadOptions {
            on_mismatch: OnMismatch::Warn,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(warned.sdl(), live.sdl());

    // a profile names what cannot be hashed
    let report = snapshot::check(
        &out,
        &registry,
        &options(),
        &FingerprintOptions {
            permission_profile: Some("v2".into()),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert_eq!(report.drift, vec!["permissionProfile".to_string()]);
    assert!(snapshot::describe_drift(&report.drift, None, None).contains("permissionProfile"));

    // an extend field the options no longer have cannot be bound
    let err = snapshot::load_schema(
        &out,
        &registry,
        &SchemaOptions::default(),
        &LoadOptions {
            skip_staleness_check: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.contains("hello"), "{err}");
    std::fs::remove_dir_all(&d).ok();
}
