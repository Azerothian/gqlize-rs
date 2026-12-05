//! Postgres row-level security, enforced by the database: the policy comes
//! from the model's `rls` declaration (installed with the generated `rls:sql`
//! DDL), and every request runs in a transaction opened with its role and
//! settings. Needs `GQLIZE_PG_URL` (`postgres://user:pass@host:port`, a role
//! that may create databases and roles); skipped without.

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::{Models, SchemaOptions};
use ormize::describe;
use ormize::rls::runtime::{RlsConfig, SettingValue};
use ormize::rls::{self, RlsOptions, RlsPolicyDeclaration, Roles};
use sea_orm::{ConnectOptions, ConnectionTrait, Database};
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
        pub owner_id: i32,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

const ROLE: &str = "gqlize_rls_member";

fn models() -> Models {
    let mut policy = RlsPolicyDeclaration::new("all");
    policy.to = Some(Roles::One(ROLE.into()));
    policy.using =
        Some(json!({ "ownerId": { "eq": rls::setting("app.user_id", "integer").unwrap() } }));
    let mut options = RlsOptions {
        enabled: true,
        ..Default::default()
    };
    options.policies.insert("owner".into(), policy);
    // with the read cache: a query's RLS transaction holds only its reads,
    // so they are cached, keyed on the reader's role and settings
    Models::new()
        .cache(ormize::cache::CacheOptions::new(Arc::new(
            ormize::cache::MemoryCacheStore::new(100),
        )))
        .model(
            describe::<note::Entity>("Note")
                .writable("ownerId")
                .rls(options),
        )
}

async fn gql(exec: &Executor, user: i64, query: &str) -> Value {
    exec.execute(Request::new(query).context(json!({ "user": { "id": user } })))
        .await
        .to_json()
}

#[tokio::test]
async fn policies_follow_the_request() {
    let Some(url) = std::env::var("GQLIZE_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("skipped: set GQLIZE_PG_URL to run the Postgres RLS test");
        return;
    };
    let db = format!("gqlize_rls_{}", std::process::id());
    let admin = Database::connect(format!("{url}/postgres")).await.unwrap();
    admin
        .execute_unprepared(&format!("CREATE DATABASE \"{db}\""))
        .await
        .unwrap();
    let mut opts = ConnectOptions::new(format!("{url}/{db}"));
    opts.max_connections(1).sqlx_logging(false);
    let conn = Database::connect(opts).await.unwrap();

    let task_conn = conn.clone();
    let result = std::panic::AssertUnwindSafe(async move {
        let conn = task_conn;
        let registry = Arc::new(models().registry().unwrap());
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
        // the policy DDL gqlize's `rls:sql` prints, and a member role
        let ddl = rls::ddl::generate_rls_sql(
            &registry,
            &rls::ddl::RlsSqlOptions {
                manage_roles: true,
                ..Default::default()
            },
        )
        .unwrap();
        conn.execute_unprepared(&ddl).await.unwrap();
        conn.execute_unprepared(&format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON notes TO {ROLE}; GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {ROLE};"
        ))
        .await
        .unwrap();
        conn.execute_unprepared(
            "INSERT INTO notes (body, owner_id) VALUES ('mine', 1), ('also mine', 1), ('theirs', 2)",
        )
        .await
        .unwrap();

        let mut engine = Engine::new(registry.clone(), conn.clone());
        engine.rls = Some(RlsConfig {
            role: Arc::new(|ctx| ctx["user"].is_object().then(|| ROLE.to_string())),
            settings: Arc::new(|ctx| match ctx["user"]["id"].as_i64() {
                Some(id) => vec![("app.user_id".to_string(), SettingValue::from(id))],
                None => vec![],
            }),
            soft_delete_flag: None,
        });
        assert!(engine.rls_active());
        let exec = Executor::new(
            gqlize::build(&registry, &SchemaOptions::default()),
            Arc::new(engine),
        );

        let list = "{ models { Note(orderBy: [idASC]) { total edges { node { body } } } } }";
        assert_eq!(
            gql(&exec, 1, list).await,
            json!({ "data": { "models": { "Note": { "total": 2, "edges": [{ "node": { "body": "mine" } }, { "node": { "body": "also mine" } }] } } } })
        );
        assert_eq!(
            gql(&exec, 2, list).await,
            json!({ "data": { "models": { "Note": { "total": 1, "edges": [{ "node": { "body": "theirs" } }] } } } })
        );
        // a row written behind the cache's back: user 1's page is served from
        // the cache (their own entry), user 2 still reads their own
        conn.execute_unprepared("INSERT INTO notes (body, owner_id) VALUES ('sneaky', 1)")
            .await
            .unwrap();
        assert_eq!(
            gql(&exec, 1, list).await["data"]["models"]["Note"]["total"],
            2
        );
        assert_eq!(
            gql(&exec, 2, list).await["data"]["models"]["Note"]["total"],
            1
        );
        // a write through gqlize invalidates (again once its transaction
        // commits): the next read sees both new rows
        let create =
            r#"mutation { models { Note(create: [{ body: "new", ownerId: 1 }]) { body } } }"#;
        assert_eq!(
            gql(&exec, 1, create).await,
            json!({ "data": { "models": { "Note": [{ "body": "new" }] } } })
        );
        assert_eq!(
            gql(&exec, 1, list).await["data"]["models"]["Note"]["total"],
            4
        );
        // a row the policy hides cannot be updated either
        let update = r#"mutation { models { Note(update: [{ where: { body: { eq: "theirs" } }, input: { body: "taken" } }]) { body } } }"#;
        assert_eq!(
            gql(&exec, 1, update).await,
            json!({ "data": { "models": { "Note": [] } } })
        );
        // nor can a row be written for someone else (WITH CHECK)
        let forge =
            r#"mutation { models { Note(create: [{ body: "forged", ownerId: 2 }]) { body } } }"#;
        let forged = gql(&exec, 1, forge).await;
        assert!(
            forged["errors"][0]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("row-level security"),
            "{forged}"
        );
        assert_eq!(
            gql(&exec, 2, list).await["data"]["models"]["Note"]["total"],
            1
        );
    });
    let outcome = tokio::spawn(result.0).await;
    conn.close().await.ok();
    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)"))
        .await
        .ok();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
