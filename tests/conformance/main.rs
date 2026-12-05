//! Conformance against the real gqlize: golden files from
//! `conformance/regen.sh`.

use std::path::PathBuf;

mod entities;
mod runtime;

use gqlize::{Definition, Registry, SchemaOptions};
use serde_json::Value;

pub fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/conformance")
}

fn load(name: &str) -> (Value, Value) {
    let read = |p: PathBuf| -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
        )
        .unwrap()
    };
    (
        read(dir().join("fixtures").join(format!("{name}.json"))),
        read(dir().join("golden").join(format!("{name}.json"))),
    )
}

/// The schema options a fixture asks for (`permissions` → role-based gates).
/// Compare an artifact with gqlize's, as the JSON text both write; on a
/// difference, name the first type (or top-level key) that differs.
fn assert_artifact(name: &str, ours: &Value, theirs: &Value) {
    let (a, b) = (
        serde_json::to_string(ours).unwrap(),
        serde_json::to_string(theirs).unwrap(),
    );
    if a == b {
        return;
    }
    for key in [
        "formatVersion",
        "fingerprint",
        "description",
        "query",
        "mutation",
        "ledger",
    ] {
        assert_eq!(
            ours.get(key),
            theirs.get(key),
            "{name}: artifact `{key}` differs"
        );
    }
    let (ta, tb) = (
        ours["types"].as_array().unwrap(),
        theirs["types"].as_array().unwrap(),
    );
    let names = |t: &Vec<Value>| {
        t.iter()
            .map(|x| x["name"].as_str().unwrap_or("").to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(ta), names(tb), "{name}: artifact type order differs");
    for (x, y) in ta.iter().zip(tb) {
        assert_eq!(
            serde_json::to_string(x).unwrap(),
            serde_json::to_string(y).unwrap(),
            "{name}: artifact type {} differs",
            x["name"]
        );
    }
    panic!("{name}: artifact differs");
}

pub fn options(fixture: &Value) -> SchemaOptions {
    let permission = fixture.get("permissions").map(|p| {
        let role = p["role"].as_str().expect("permissions.role");
        let opts = ormize::permission::RoleBasedOptions::from_json(&p["options"]);
        std::sync::Arc::new(ormize::permission::RoleBased::new(role, &p["rules"], opts))
            as std::sync::Arc<dyn ormize::permission::Permission>
    });
    // `ormize.csv`: `true`, or the instance-wide limits
    let csv = match fixture.pointer("/ormize/csv") {
        Some(Value::Bool(true)) => Some(Default::default()),
        Some(Value::Object(o)) => {
            let d = ormize::csv::CsvLimits::default();
            let n = |k: &str, v: usize| {
                o.get(k)
                    .and_then(|x| x.as_u64())
                    .map(|x| x as usize)
                    .unwrap_or(v)
            };
            Some(ormize::csv::CsvLimits {
                max_rows: n("maxRows", d.max_rows),
                max_bytes: n("maxBytes", d.max_bytes),
                max_files: n("maxFiles", d.max_files),
            })
        }
        _ => None,
    };
    SchemaOptions {
        permission,
        csv,
        ..Default::default()
    }
}

fn definitions(fixture: &Value) -> Vec<Definition> {
    serde_json::from_value(fixture["definitions"].clone()).expect("definitions parse")
}

/// Compare line by line, so a failure shows where the SDL first differs.
fn assert_sdl(name: &str, ours: &str, golden: &str) {
    if ours == golden {
        return;
    }
    let (a, b): (Vec<&str>, Vec<&str>) = (ours.lines().collect(), golden.lines().collect());
    let first = a
        .iter()
        .zip(&b)
        .position(|(x, y)| x != y)
        .unwrap_or(a.len().min(b.len()));
    let from = first.saturating_sub(5);
    let show = |v: &[&str]| v[from.min(v.len())..(first + 8).min(v.len())].join("\n");
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("gqlize-rs-{name}.graphql"));
    std::fs::write(&out, ours).ok();
    panic!(
        "{name}: SDL differs at line {} (ours {} lines, gqlize {}); ours written to {}\n--- ours\n{}\n--- gqlize\n{}",
        first + 1,
        a.len(),
        b.len(),
        out.display(),
        show(&a),
        show(&b)
    );
}

fn sdl_matches(name: &str) {
    let (fixture, golden) = load(name);
    let registry = Registry::new(definitions(&fixture)).unwrap();
    let schema = gqlize::build(&registry, &SchemaOptions::default());
    assert_sdl(name, &schema.sdl(), golden["sdl"].as_str().unwrap());
}

#[test]
fn basic_sdl() {
    sdl_matches("basic");
}

#[test]
fn types_sdl() {
    sdl_matches("types");
}

/// The registry derived from SeaORM entities prints the same SDL as the
/// fixture's gqlize definitions (and so as gqlize).
#[test]
fn basic_entities_sdl() {
    let (_, golden) = load("basic");
    let registry = entities::basic::models().registry().unwrap();
    let schema = gqlize::build(&registry, &SchemaOptions::default());
    assert_sdl(
        "basic-entities",
        &schema.sdl(),
        golden["sdl"].as_str().unwrap(),
    );
}

#[tokio::test]
async fn basic_responses() {
    let (fixture, golden) = load("basic");
    runtime::run_fixture(&fixture, &golden, entities::basic::models()).await;
}

/// Every fixture with entities: entity-derived SDL and responses.
macro_rules! conformance {
    ($($name:ident),*) => {$(
        mod $name {
            use super::*;

            #[test]
            fn sdl() {
                let (fixture, golden) = load(stringify!($name));
                let registry = entities::$name::models().registry().unwrap();
                let schema = gqlize::build(&registry, &options(&fixture));
                assert_sdl(stringify!($name), &schema.sdl(), golden["sdl"].as_str().unwrap());
                assert_eq!(gqlize::validate_schema(&schema), Vec::<String>::new());
            }

            #[tokio::test]
            async fn responses() {
                let (fixture, golden) = load(stringify!($name));
                runtime::run_fixture(&fixture, &golden, entities::$name::models()).await;
            }

            /// The schema artifact is gqlize's, byte for byte (fingerprint,
            /// types, bindings, ledger), and gqlize's artifact loads back as
            /// the same schema.
            #[test]
            fn artifact() {
                use gqlize::snapshot;
                let (fixture, golden) = load(stringify!($name));
                let registry = entities::$name::models().registry().unwrap();
                let options = options(&fixture);
                let schema = gqlize::build(&registry, &options);
                let fp = snapshot::fingerprint(&registry, &options, &Default::default());
                let ours = snapshot::snapshot_schema(&schema, &registry, Some(fp)).unwrap();
                assert_artifact(stringify!($name), &ours.0, &golden["artifact"]);
                let theirs = snapshot::SchemaSnapshot(golden["artifact"].clone());
                let materialized = snapshot::materialize_schema(&theirs, &registry, &options).unwrap();
                assert_sdl(stringify!($name), &materialized.sdl(), golden["sdl"].as_str().unwrap());
            }

            /// The same fixture on Postgres (`GQLIZE_PG_URL`; skipped without).
            #[tokio::test]
            async fn pg_responses() {
                let (fixture, _) = load(stringify!($name));
                runtime::run_fixture_on("postgres", stringify!($name), &fixture, entities::$name::models()).await;
            }

            /// The same fixture on MySQL (`GQLIZE_MYSQL_URL`; skipped without).
            #[tokio::test]
            async fn mysql_responses() {
                let (fixture, _) = load(stringify!($name));
                runtime::run_fixture_on("mysql", stringify!($name), &fixture, entities::$name::models()).await;
            }
        }
    )*};
}

conformance!(
    paging,
    filters,
    relations,
    mutations,
    softdelete,
    errors,
    perm_reader,
    perm_writer,
    perm_hidden,
    scope_rows,
    scope_throw,
    scope_more,
    scope_forged,
    deprecations,
    global_filters,
    btm,
    methods,
    where_operators,
    hooks,
    model_hooks,
    overrides,
    method_keys,
    apply,
    csv_export,
    csv_upload,
    find_hooks,
    method_io,
    instance_options,
    type_values,
    fragment_args
);

#[test]
fn softdelete_definitions_sdl() {
    sdl_matches("softdelete");
}

/// Sequelize's default foreign key names (`ProjectId`, `charterId`, `ownerId`).
#[test]
fn default_keys_definitions_sdl() {
    sdl_matches("default_keys");
}

#[test]
fn deprecations_definitions_sdl() {
    sdl_matches("deprecations");
}

/// belongsToMany: a plain join table and a registered through model.
#[test]
fn btm_definitions_sdl() {
    sdl_matches("btm");
}

#[test]
fn methods_definitions_sdl() {
    sdl_matches("methods");
}

#[test]
fn where_operators_definitions_sdl() {
    sdl_matches("where_operators");
}

/// `options.extend`: Rust resolvers for the fixture's JS ones.
mod extend {
    use super::*;
    use gqlize::ExtendField;
    use ormize::entity::Db;
    use ormize::read::ListQuery;
    use serde_json::json;

    fn options() -> SchemaOptions {
        let mut o = SchemaOptions::default();
        o.extend_query.insert(
            "hello".into(),
            ExtendField::new("String", |c| async move {
                let name = c
                    .args
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("world")
                    .to_string();
                Ok(json!(format!("hello {name}")))
            })
            .arg("name", "String"),
        );
        o.extend_query.insert(
            "taskCount".into(),
            ExtendField::new("Int!", |c| async move {
                let reader = ormize::read::Reader::new(
                    &c.registry,
                    sea_orm::ConnectionTrait::get_database_backend(&c.conn),
                );
                let n = reader
                    .count(Db::Conn(&c.conn), "Task", &ListQuery::default())
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!(n))
            })
            .description("All tasks"),
        );
        o.extend_query.insert(
            "boom".into(),
            ExtendField::new("String", |_| async move { Err("boom".to_string()) }),
        );
        o.extend_mutation.insert(
            "resetDone".into(),
            ExtendField::new("Int", |c| async move {
                let writer = ormize::write::Writer {
                    registry: &c.registry,
                    backend: sea_orm::ConnectionTrait::get_database_backend(&c.conn),
                    conn: &c.conn,
                    keys: &ormize::write::RawKeys,
                    scope: None,
                    args: serde_json::Value::Null,
                };
                let entry =
                    json!({ "where": { "done": { "eq": true } }, "input": { "done": false } });
                let rows = writer
                    .update(Db::Conn(&c.conn), "Task", &entry)
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!(rows.len()))
            }),
        );
        o
    }

    #[test]
    fn sdl() {
        let (_, golden) = load("extend");
        let registry = entities::basic::models().registry().unwrap();
        let schema = gqlize::build(&registry, &options());
        assert_sdl("extend", &schema.sdl(), golden["sdl"].as_str().unwrap());
    }

    #[tokio::test]
    async fn responses() {
        let (fixture, golden) = load("extend");
        runtime::run_fixture_with(&fixture, &golden, entities::basic::models(), options()).await;
    }
}

#[test]
fn overrides_definitions_sdl() {
    sdl_matches("overrides");
}

#[test]
fn method_keys_definitions_sdl() {
    sdl_matches("method_keys");
}

#[test]
fn apply_definitions_sdl() {
    sdl_matches("apply");
}

/// `options.id` / `options.cursor`: gqlize's shipped codecs.
mod codecs {
    use super::*;
    use gqlize::codec::{PlainCursorCodec, PrefixIdCodec, RawIdCodec, SignedCursorCodec};
    use std::sync::Arc;

    fn prefixed() -> SchemaOptions {
        let mut prefixes = indexmap::IndexMap::new();
        prefixes.insert("Item".to_string(), "itm_".to_string());
        prefixes.insert("Task".to_string(), "tsk_".to_string());
        SchemaOptions {
            id: Some(Arc::new(PrefixIdCodec { prefixes, pad: 4 })),
            cursor: Some(Arc::new(PlainCursorCodec)),
            ..Default::default()
        }
    }

    fn raw() -> SchemaOptions {
        SchemaOptions {
            id: Some(Arc::new(RawIdCodec)),
            cursor: Some(Arc::new(SignedCursorCodec::new("s3cret").unwrap())),
            ..Default::default()
        }
    }

    #[test]
    fn sdl() {
        for (name, options) in [("codecs", prefixed()), ("codecs_raw", raw())] {
            let (_, golden) = load(name);
            let registry = entities::basic::models().registry().unwrap();
            let schema = gqlize::build(&registry, &options);
            assert_sdl(name, &schema.sdl(), golden["sdl"].as_str().unwrap());
        }
    }

    #[tokio::test]
    async fn prefixed_responses() {
        let (fixture, golden) = load("codecs");
        runtime::run_fixture_with(&fixture, &golden, entities::basic::models(), prefixed()).await;
    }

    #[tokio::test]
    async fn raw_responses() {
        let (fixture, golden) = load("codecs_raw");
        runtime::run_fixture_with(&fixture, &golden, entities::basic::models(), raw()).await;
    }
}

/// gqlize's own scalars (`GQLTBigInt`, `IP`) on `extend` fields.
mod scalars {
    use super::*;
    use gqlize::ExtendField;
    use serde_json::{json, Value};

    fn options() -> SchemaOptions {
        let mut o = SchemaOptions::default();
        o.extend_query.insert(
            "big".into(),
            ExtendField::new("GQLTBigInt", |c| async move {
                Ok(match c.args.get("n").and_then(|n| n.as_str()) {
                    Some(n) => json!((n.parse::<i128>().unwrap_or(0) * 2).to_string()),
                    None => Value::Null,
                })
            })
            .arg("n", "GQLTBigInt"),
        );
        o.extend_query.insert(
            "ip".into(),
            ExtendField::new("IP", |c| async move {
                Ok(c.args.get("v").cloned().unwrap_or(Value::Null))
            })
            .arg("v", "IP"),
        );
        o.extend_query.insert(
            "badIp".into(),
            ExtendField::new("IP", |_| async move { Ok(json!("999.1.1.1")) }),
        );
        o
    }

    #[test]
    fn sdl() {
        let (_, golden) = load("scalars");
        let registry = entities::basic::models().registry().unwrap();
        let schema = gqlize::build(&registry, &options());
        assert_sdl("scalars", &schema.sdl(), golden["sdl"].as_str().unwrap());
    }

    #[tokio::test]
    async fn responses() {
        let (fixture, golden) = load("scalars");
        runtime::run_fixture_with(&fixture, &golden, entities::basic::models(), options()).await;
    }
}

/// The CSV fixtures' JSON definitions give the same SDL as their entities.
#[test]
fn csv_definitions_sdl() {
    for name in ["csv_export", "csv_upload"] {
        let (fixture, golden) = load(name);
        let registry = Registry::new(definitions(&fixture)).unwrap();
        let schema = gqlize::build(&registry, &options(&fixture));
        assert_sdl(
            &format!("{name}-definitions"),
            &schema.sdl(),
            golden["sdl"].as_str().unwrap(),
        );
    }
}

/// `writableForeignKeys` over JSON definitions gives the same SDL.
#[test]
fn writable_foreign_keys_definitions_sdl() {
    let (fixture, golden) = load("instance_options");
    let mut registry = Registry::new(definitions(&fixture)).unwrap();
    registry.writable_foreign_keys();
    let schema = gqlize::build(&registry, &options(&fixture));
    assert_sdl(
        "instance_options-definitions",
        &schema.sdl(),
        golden["sdl"].as_str().unwrap(),
    );
}

/// graphql-js OneOf input objects (`@oneOf`), on an `extend` field.
mod one_of {
    use super::*;
    use gqlize::ir::{InputValue, TypeDef, TypeRef};
    use gqlize::ExtendField;

    fn options() -> SchemaOptions {
        let mut o = SchemaOptions::default();
        o.extend_query.insert(
            "find".into(),
            ExtendField::new("String", |c| async move {
                Ok(serde_json::json!(
                    serde_json::to_string(&c.args["by"]).unwrap()
                ))
            })
            .arg("by", "TaskBy!")
            .with_type(TypeDef::Input {
                name: "TaskBy".into(),
                description: Some("Find a task one way".into()),
                fields: vec![
                    InputValue::new("id", TypeRef::named("ID")),
                    InputValue::new("name", TypeRef::named("String")),
                    InputValue::new("rank", TypeRef::named("Int")),
                ],
                one_of: true,
            }),
        );
        o
    }

    #[test]
    fn sdl() {
        let (_, golden) = load("one_of");
        let registry = entities::basic::models().registry().unwrap();
        let schema = gqlize::build(&registry, &options());
        assert_sdl("one_of", &schema.sdl(), golden["sdl"].as_str().unwrap());
    }

    #[tokio::test]
    async fn responses() {
        let (fixture, golden) = load("one_of");
        runtime::run_fixture_with(&fixture, &golden, entities::basic::models(), options()).await;
    }

    /// graphql-js `validateOneOfInputObjectField`.
    #[test]
    fn schema_rules() {
        let mut o = options();
        let find = o.extend_query.get_mut("find").unwrap();
        if let Some(TypeDef::Input { fields, .. }) = find.types.last_mut() {
            fields[0].ty = TypeRef::named("ID").non_null();
            fields[1].default = Some("\"x\"".into());
        }
        let registry = entities::basic::models().registry().unwrap();
        let errors = gqlize::try_build(&registry, &o).unwrap_err();
        assert!(
            errors.contains("OneOf input field TaskBy.id must be nullable."),
            "{errors}"
        );
        assert!(
            errors.contains("OneOf input field TaskBy.name cannot have a default value."),
            "{errors}"
        );
    }
}

/// graphql-js 17 incremental delivery (`@defer`, `@stream`), with the
/// directives added as gqlize's `options.root.directives`.
mod defer_stream {
    use super::*;
    use gqlize::ir::DirectiveDef;

    fn options() -> SchemaOptions {
        SchemaOptions {
            directives: vec![DirectiveDef::defer(), DirectiveDef::stream()],
            ..Default::default()
        }
    }

    #[test]
    fn sdl() {
        let (_, golden) = load("defer_stream");
        let registry = entities::basic::models().registry().unwrap();
        let schema = gqlize::build(&registry, &options());
        assert_sdl(
            "defer_stream",
            &schema.sdl(),
            golden["sdl"].as_str().unwrap(),
        );
        assert_eq!(gqlize::validate_schema(&schema), Vec::<String>::new());
    }

    #[tokio::test]
    async fn responses() {
        let (fixture, golden) = load("defer_stream");
        runtime::run_fixture_with(&fixture, &golden, entities::basic::models(), options()).await;
    }
}
