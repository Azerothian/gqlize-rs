//! `fixtures/method_keys.json`: exposed instance methods that are sortable
//! and filterable.

use gqlize::Models;
use ormize::definition::{ExposedMethod, MethodType};
use ormize::describe;
use serde_json::json;

use super::basic::{item, task};

pub fn models() -> Models {
    let mut upper = ExposedMethod::returns(MethodType::gql("String"));
    upper.order_by = Some(json!(["name"]));
    upper.where_ = Some(json!("name"));
    let mut rank = ExposedMethod::returns(MethodType::gql("Int")).deprecated("Use done");
    rank.order_by = Some(json!(true));
    let mut flag = ExposedMethod::returns(MethodType::gql("Boolean"));
    flag.where_ = Some(json!({ "type": { "$type": "Boolean" }, "operators": ["eq", "ne"] }));
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .instance_method("upperName", upper, |c| async move {
                    let row = c.row.unwrap_or_default();
                    Ok(json!(row
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or_default()
                        .to_uppercase()))
                })
                .instance_method("doneRank", rank, |c| async move {
                    let row = c.row.unwrap_or_default();
                    Ok(json!(if row.get("done") == Some(&json!(true)) {
                        1
                    } else {
                        0
                    }))
                })
                .method_order_by("doneRank", |desc| {
                    vec![("done".into(), desc), ("id".into(), desc)]
                })
                .instance_method("doneFlag", flag, |c| async move {
                    let row = c.row.unwrap_or_default();
                    Ok(row.get("done").cloned().unwrap_or(serde_json::Value::Null))
                })
                .instance_method(
                    "doneWide",
                    {
                        let mut m = ExposedMethod::returns(MethodType::gql("Boolean"));
                        m.fields = Some(json!(["done"]));
                        m
                    },
                    |c| async move {
                        let row = c.row.unwrap_or_default();
                        Ok(row.get("done").cloned().unwrap_or(serde_json::Value::Null))
                    },
                )
                .method_where("doneFlag", |v| {
                    let done = match v.get("eq") {
                        Some(e) => e.clone(),
                        None => json!(!v.get("ne").and_then(|n| n.as_bool()).unwrap_or(false)),
                    };
                    Ok(json!({ "done": { "eq": done } }))
                }),
        )
}
