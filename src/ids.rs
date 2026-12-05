//! gqlize's global-id translation (`replaceIdDeep`, `decodeGlobalId`) as the
//! data layer's [`KeyTranslator`]: global ids in `where` trees and inputs
//! become raw keys before ormize sees them.

use ormize::model::{Model, Registry};
use ormize::write::KeyTranslator;
use ormize::OrmError;
use serde_json::{Map, Value};

/// Decodes against `registry`. `report_as` names the model in mismatch errors
/// when set (the mutation path reports the root field's model); otherwise the
/// model whose filter is being decoded is named.
pub struct GlobalIds<'a> {
    pub registry: &'a Registry,
    pub report_as: Option<String>,
    /// gqlize `options.id`.
    pub codec: &'a dyn crate::codec::IdCodec,
}

impl GlobalIds<'_> {
    /// The type a global key of `model` must carry, or `None` for an
    /// ordinary field.
    fn target(model: &Model, field: &str) -> Option<String> {
        let f = model.field(field)?;
        if f.primary_key || f.foreign_key {
            Some(
                f.foreign_target
                    .clone()
                    .unwrap_or_else(|| model.name.clone()),
            )
        } else {
            None
        }
    }

    /// `decodeGlobalId` for one value.
    pub fn decode(
        &self,
        model: &str,
        field: &str,
        target: &str,
        s: &str,
    ) -> Result<Value, OrmError> {
        // `decodeGlobalId`: not one of the codec's ids → passed through; a
        // codec that carries types must carry this one
        match self.codec.decode(s, Some(target)) {
            Some((ty, id)) => {
                if !self.codec.carries_type() || ty.is_empty() || ty == target {
                    Ok(Value::String(id))
                } else {
                    let owner = self.report_as.as_deref().unwrap_or(model);
                    let mut ext = Map::new();
                    ext.insert("code".into(), Value::from("GLOBAL_ID_TYPE_MISMATCH"));
                    ext.insert("field".into(), Value::from(format!("{owner}.{field}")));
                    ext.insert("expected".into(), Value::from(target));
                    ext.insert("received".into(), Value::from(ty.clone()));
                    Err(OrmError::with_extensions(
                        format!("gqlize: \"{owner}.{field}\" expects a \"{target}\" id, but the id given is a \"{ty}\" id"),
                        ext,
                    ))
                }
            }
            _ => Ok(Value::String(s.to_string())),
        }
    }

    /// Every string leaf under `v` (operators, list elements) decoded.
    fn decode_leaves(
        &self,
        model: &str,
        field: &str,
        target: &str,
        v: &Value,
    ) -> Result<Value, OrmError> {
        Ok(match v {
            Value::String(s) => self.decode(model, field, target, s)?,
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|x| self.decode_leaves(model, field, target, x))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(o) => {
                let mut out = Map::new();
                for (k, x) in o {
                    out.insert(k.clone(), self.decode_leaves(model, field, target, x)?);
                }
                Value::Object(out)
            }
            other => other.clone(),
        })
    }

    fn model(&self, name: &str) -> Result<&Model, OrmError> {
        self.registry
            .model(name)
            .ok_or_else(|| OrmError::msg(format!("unknown model `{name}`")))
    }
}

impl KeyTranslator for GlobalIds<'_> {
    fn where_(&self, model: &str, tree: &Value) -> Result<Value, OrmError> {
        let m = self.model(model)?;
        let Value::Object(o) = tree else {
            return Ok(tree.clone());
        };
        let mut out = Map::new();
        for (k, v) in o {
            let nv = match k.as_str() {
                "and" | "or" => match v {
                    Value::Array(a) => Value::Array(
                        a.iter()
                            .map(|x| self.where_(model, x))
                            .collect::<Result<_, _>>()?,
                    ),
                    other => other.clone(),
                },
                field => match Self::target(m, field) {
                    Some(t) => self.decode_leaves(model, field, &t, v)?,
                    None => v.clone(),
                },
            };
            out.insert(k.clone(), nv);
        }
        Ok(Value::Object(out))
    }

    fn input(
        &self,
        model: &str,
        input: &Map<String, Value>,
    ) -> Result<Map<String, Value>, OrmError> {
        let m = self.model(model)?;
        let mut out = Map::new();
        for (k, v) in input {
            let nv = match (Self::target(m, k), v) {
                (Some(t), Value::String(s)) => self.decode(model, k, &t, s)?,
                (Some(t), Value::Number(n)) => self.decode(model, k, &t, &n.to_string())?,
                _ => v.clone(),
            };
            out.insert(k.clone(), nv);
        }
        Ok(out)
    }

    fn normalize(
        &self,
        model: &str,
        input: Map<String, Value>,
    ) -> Result<Map<String, Value>, OrmError> {
        let m = self.model(model)?;
        let mut out = Map::new();
        for (k, nv) in input {
            // a decoded key is text; an integer column holds a number (the
            // row a write returns is read by later lookups)
            let integer = m.fields.get(&k).is_some_and(|f| {
                matches!(
                    f.data_type.name.as_str(),
                    "INTEGER" | "BIGINT" | "SMALLINT" | "TINYINT" | "MEDIUMINT"
                )
            });
            let nv = match nv {
                Value::String(s) if integer => s
                    .parse::<i64>()
                    .map(Value::from)
                    .unwrap_or(Value::String(s)),
                other => other,
            };
            out.insert(k, nv);
        }
        Ok(out)
    }
}
