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

mod list {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "lists")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
        #[sea_orm(has_many)]
        pub entries: HasMany<super::entry::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod entry {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "entries")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub body: String,
        pub list_id: Option<i32>,
        #[sea_orm(belongs_to, from = "list_id", to = "id")]
        pub list: HasOne<super::list::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

const PLAIN_ROLE: &str = "gqlize_rls_plain";

/// Models of which none declares `rls`: an explicit `RlsConfig` still runs
/// every request in a transaction as its role, methods included. In a
/// mutation a failed method leaves nothing behind (gqlize runs it in a
/// transaction of its own), sibling fields keep their writes, and a
/// transaction a database error aborted is reported, not silently lost.
#[tokio::test]
async fn an_rls_config_runs_every_request_as_its_role() {
    use ormize::adapter::{ColumnSpec, Stmt};
    use ormize::definition::{ExposedMethod, MethodType};
    use sea_orm::sea_query::{ColumnType, Value as SqlValue};

    let Some(url) = std::env::var("GQLIZE_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("skipped: set GQLIZE_PG_URL to run the Postgres RLS test");
        return;
    };
    let db = format!("gqlize_rls_plain_{}", std::process::id());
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
        let insert = |title: &'static str| {
            move |c: ormize::model::MethodCall| async move {
                c.conn
                    .execute(Stmt::raw(format!(
                        "INSERT INTO lists (title) VALUES ('{title}')"
                    )))
                    .await?;
                Ok(json!(1))
            }
        };
        let fail_after = insert("ghost");
        let registry = Arc::new(
            Models::new()
                .model(
                    describe::<list::Entity>("List")
                        .has_many("entries", list::Relation::Entry)
                        .class_method(
                            "query",
                            "whoami",
                            ExposedMethod::returns(MethodType::gql("String")),
                            |c| async move {
                                let rows = c
                                    .conn
                                    .query(
                                        Stmt::raw("SELECT current_user::text AS u"),
                                        &[ColumnSpec::new("u", ColumnType::Text)],
                                    )
                                    .await?;
                                Ok(match rows.into_iter().flatten().next() {
                                    Some(SqlValue::String(Some(u))) => json!(u.to_string()),
                                    _ => Value::Null,
                                })
                            },
                        )
                        .class_method(
                            "mutations",
                            "add",
                            ExposedMethod::returns(MethodType::gql("Int")),
                            insert("kept"),
                        )
                        .class_method(
                            "mutations",
                            "addThenFail",
                            ExposedMethod::returns(MethodType::gql("Int")),
                            move |c| {
                                let write = fail_after(c);
                                async move {
                                    write.await?;
                                    Err(ormize::OrmError::msg("failed after writing"))
                                }
                            },
                        ),
                )
                .model(describe::<entry::Entity>("Entry").belongs_to("list", entry::Relation::List))
                .registry()
                .unwrap(),
        );
        assert!(registry
            .models
            .values()
            .all(|m| m.definition.options.rls.is_none()));
        for name in ["List", "Entry"] {
            let m = registry.model(name).unwrap();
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
        conn.execute_unprepared(&format!(
            "DO $$ BEGIN CREATE ROLE {PLAIN_ROLE} NOLOGIN; EXCEPTION WHEN duplicate_object THEN NULL; END $$; \
             GRANT SELECT, INSERT, UPDATE, DELETE ON lists, entries TO {PLAIN_ROLE}; \
             GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {PLAIN_ROLE};"
        ))
        .await
        .unwrap();

        let mut engine = Engine::new(registry.clone(), conn.clone());
        engine.rls = Some(RlsConfig {
            role: Arc::new(|_| Some(PLAIN_ROLE.to_string())),
            settings: Arc::new(|_| vec![]),
            soft_delete_flag: None,
        });
        assert!(engine.rls_active());
        let exec = Executor::new(
            gqlize::try_build(&registry, &SchemaOptions::default()).unwrap(),
            Arc::new(engine),
        );
        let titles = || async {
            let rows = conn
                .query_all_raw(sea_orm::Statement::from_string(
                    conn.get_database_backend(),
                    "SELECT title FROM lists ORDER BY id",
                ))
                .await
                .unwrap();
            rows.iter()
                .map(|r| r.try_get::<String>("", "title").unwrap())
                .collect::<Vec<_>>()
        };

        // the request (and a method in it) runs as the configured role
        assert_eq!(
            gql(&exec, 1, "{ classMethods { List { whoami } } }").await,
            json!({ "data": { "classMethods": { "List": { "whoami": PLAIN_ROLE } } } })
        );

        // a method that fails after writing leaves nothing; the fields around
        // it keep theirs
        let mixed = r#"mutation {
            models { List(create: [{ title: "a" }]) { title } }
            classMethods { List { addThenFail add } }
        }"#;
        let out = gql(&exec, 1, mixed).await;
        assert_eq!(out["errors"][0]["message"], "failed after writing", "{out}");
        assert_eq!(
            out["errors"][0]["path"],
            json!(["classMethods", "List", "addThenFail"])
        );
        assert_eq!(out["errors"].as_array().unwrap().len(), 1, "{out}");
        assert_eq!(
            out["data"],
            json!({
                "models": { "List": [{ "title": "a" }] },
                "classMethods": { "List": { "addThenFail": null, "add": 1 } }
            })
        );
        assert_eq!(titles().await, vec!["a", "kept"]);

        // an entry the database fails rolls back alone (gqlize: one
        // transaction per entry), without aborting the request's
        let entries = r#"mutation { models {
            List(create: [{ title: "b" }]) { title }
            Entry(update: [{ where: { body: { contains: ["x"] } }, input: { body: "y" } }]) { body }
        } }"#;
        let out = gql(&exec, 1, entries).await;
        assert_eq!(out["errors"].as_array().map(Vec::len), Some(1), "{out}");
        assert_eq!(
            out["errors"][0]["path"],
            json!(["models", "Entry"]),
            "{out}"
        );
        assert_eq!(titles().await, vec!["a", "kept", "b"]);

        // a database error outside any write aborts the transaction: the
        // response says it was rolled back, and nothing of it stays
        let aborted = r#"mutation { models { List(create: [{ title: "lost" }]) {
            title entries(where: { body: { contains: ["x"] } }) { total }
        } } }"#;
        let out = gql(&exec, 1, aborted).await;
        let messages: Vec<&str> = out["errors"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["message"].as_str())
            .collect();
        assert!(
            messages
                .last()
                .is_some_and(|m| m.starts_with("the request's transaction was rolled back: ")),
            "{out}"
        );
        assert_eq!(titles().await, vec!["a", "kept", "b"]);
        // and the next request runs normally
        assert_eq!(
            gql(&exec, 1, "{ models { List { total } } }").await,
            json!({ "data": { "models": { "List": { "total": 3 } } } })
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
