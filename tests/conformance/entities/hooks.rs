//! `fixtures/hooks.json`: the basic models, with `before` / `after` on Task
//! doing what the fixture's JS does.

use gqlize::Models;
use ormize::describe;
use ormize::model::Event;
use ormize::OrmError;
use serde_json::{json, Value};

use super::basic::{item, task};

fn append(v: &mut Value, suffix: &str) {
    if let Some(Value::String(s)) = v.get_mut("name") {
        s.push_str(suffix);
    }
}

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .before(|h| {
                    let mut v = h.value;
                    match h.event {
                        Event::Query => {
                            let w = v
                                .get("where")
                                .cloned()
                                .filter(|w| !w.is_null())
                                .unwrap_or(json!({}));
                            v["where"] = json!({ "and": [w, { "done": { "eq": false } }] });
                        }
                        Event::MutationCreate => append(&mut v, "!"),
                        Event::MutationUpdate => {
                            if let Some(Value::String(s)) = v.get_mut("name") {
                                *s = s.to_uppercase();
                            }
                        }
                        Event::MutationDelete => {
                            if v["name"] == "Keep" {
                                return Err(OrmError::msg("cannot delete Keep"));
                            }
                        }
                        Event::Output => {}
                    }
                    Ok(v)
                })
                .after(|h| {
                    let mut v = h.value;
                    match h.event {
                        Event::Output => append(&mut v, " *"),
                        Event::MutationCreate => append(&mut v, " (new)"),
                        _ => {}
                    }
                    Ok(v)
                }),
        )
}
