//! `fixtures/method_io.json`: exposed instance methods with `input` (it
//! reshapes a root list's query) and `include` (it loads a relation onto the
//! row the method reads).

use gqlize::Models;
use ormize::definition::{ExposedMethod, MethodArg, MethodType};
use ormize::describe;
use serde_json::{json, Value};

use super::basic::{item, task};

pub fn models() -> Models {
    let mut item_label = ExposedMethod::returns(MethodType::gql("String"));
    item_label.include = Some(json!({ "item": {} }));
    let mut limit_to = ExposedMethod::returns(MethodType::gql("Int"));
    limit_to.args.insert(
        "n".into(),
        MethodArg {
            type_: MethodType::gql("Int"),
            description: None,
        },
    );
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .instance_method(
                    "onlyDone",
                    ExposedMethod::returns(MethodType::gql("Boolean")),
                    |c| async move {
                        Ok(c.row
                            .unwrap_or_default()
                            .get("done")
                            .cloned()
                            .unwrap_or(Value::Null))
                    },
                )
                .method_input("onlyDone", |c| {
                    let mut p = c.params;
                    let w = p
                        .get("where")
                        .cloned()
                        .filter(|w| !w.is_null())
                        .unwrap_or(json!({}));
                    p["where"] = json!({ "and": [w, { "done": { "eq": true } }] });
                    Ok(p)
                })
                .instance_method("itemLabel", item_label, |c| async move {
                    let row = c.row.unwrap_or_default();
                    Ok(row
                        .get("item")
                        .and_then(|i| i.get("label"))
                        .cloned()
                        .unwrap_or(Value::Null))
                })
                .instance_method("limitTo", limit_to, |c| async move {
                    Ok(c.row
                        .unwrap_or_default()
                        .get("id")
                        .cloned()
                        .unwrap_or(Value::Null))
                })
                .method_input("limitTo", |c| {
                    let mut p = c.params;
                    p["limit"] = c.args["n"].clone();
                    Ok(p)
                }),
        )
}
