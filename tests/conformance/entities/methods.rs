//! `fixtures/methods.json`: the basic models, with class and instance
//! methods whose Rust closures do what the fixture's JS does.

use gqlize::Models;
use ormize::definition::{ExposedMethod, MethodType};
use ormize::describe;
use ormize::entity::Db;
use ormize::read::ListQuery;
use ormize::write::{RawKeys, Writer};
use serde_json::{json, Value};

use super::basic::{item, task};

fn by(field: &str, v: Value) -> Option<Value> {
    Some(json!({ field: { "eq": v } }))
}

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .class_method(
                    "query",
                    "countDone",
                    ExposedMethod::returns(MethodType::gql("Int!")).arg("done", "Boolean"),
                    |c| async move {
                        let done = c.args.get("done").cloned().filter(|v| !v.is_null()).unwrap_or(json!(true));
                        let q = ListQuery { where_: by("done", done), ..Default::default() };
                        Ok(json!(c.reader().count(Db::Conn(&c.conn), "Task", &q).await?))
                    },
                )
                .class_method(
                    "query",
                    "byName",
                    ExposedMethod::returns(MethodType::model("Task[]")).arg("name", "String!"),
                    |c| async move {
                        let q = ListQuery {
                            where_: by("name", c.args["name"].clone()),
                            order: vec![("id".into(), false)],
                            ..Default::default()
                        };
                        let rows = c.reader().list(Db::Conn(&c.conn), "Task", &q).await?;
                        Ok(Value::Array(rows.into_iter().map(Value::Object).collect()))
                    },
                )
                .class_method(
                    "query",
                    "first",
                    ExposedMethod::returns(MethodType::model("Task")),
                    |c| async move {
                        let q = ListQuery { limit: Some(1), ..Default::default() };
                        let rows = c.reader().list(Db::Conn(&c.conn), "Task", &q).await?;
                        Ok(rows.into_iter().next().map(Value::Object).unwrap_or(Value::Null))
                    },
                )
                .class_method(
                    "mutations",
                    "rename",
                    ExposedMethod::returns(MethodType::gql("Int")).arg("from", "String!").arg("to", "String!"),
                    |c| async move {
                        let writer = Writer {
                            registry: &c.registry,
                            backend: c.reader().backend,
                            conn: &c.conn,
                            keys: &RawKeys,
                            scope: None,
                            args: serde_json::Value::Null,
                        };
                        let entry = json!({ "where": { "name": { "eq": c.args["from"] } }, "input": { "name": c.args["to"] } });
                        writer.update(Db::Conn(&c.conn), "Task", &entry).await?;
                        let q = ListQuery { where_: by("name", c.args["to"].clone()), ..Default::default() };
                        Ok(json!(c.reader().count(Db::Conn(&c.conn), "Task", &q).await?))
                    },
                )
                .class_method_comment("countDone", "How many tasks are done")
                .class_method_deprecated("first", "Use byName")
                .instance_method(
                    "shout",
                    ExposedMethod::returns(MethodType::gql("String")).arg("suffix", "String"),
                    |c| async move {
                        let row = c.row.unwrap_or_default();
                        let name = row["name"].as_str().unwrap_or_default().to_uppercase();
                        let suffix = c.args.get("suffix").and_then(|s| s.as_str()).unwrap_or_default().to_string();
                        Ok(json!(name + &suffix))
                    },
                )
                .instance_method(
                    "pair",
                    ExposedMethod::returns(MethodType::gql("[Int]")).deprecated("Not useful"),
                    |c| async move {
                        let row = c.row.unwrap_or_default();
                        Ok(json!([row["id"], row["name"].as_str().unwrap_or_default().len()]))
                    },
                )
                .field_comment("shout", "The name, loudly"),
        )
}
