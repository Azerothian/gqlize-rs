//! `fixtures/find_hooks.json`: Task's Sequelize find / count hooks hide the
//! row named "Hidden" and mark every found name with `!`.

use gqlize::Models;
use ormize::describe;
use serde_json::{json, Value};

use super::basic::{item, task};

fn hide(options: &mut Value) -> Result<(), ormize::OrmError> {
    let w = options
        .get("where")
        .cloned()
        .filter(|w| !w.is_null())
        .unwrap_or(json!({}));
    options["where"] = json!({ "and": [w, { "name": { "ne": "Hidden" } }] });
    Ok(())
}

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .hook("beforeFind", hide)
                .hook("beforeCount", hide)
                .hook("afterFind", |result| {
                    let rows: Vec<&mut Value> = match result {
                        Value::Array(a) => a.iter_mut().collect(),
                        Value::Null => vec![],
                        one => vec![one],
                    };
                    for r in rows {
                        if let Some(Value::String(n)) = r.get_mut("name") {
                            n.push('!');
                        }
                    }
                    Ok(())
                }),
        )
}
