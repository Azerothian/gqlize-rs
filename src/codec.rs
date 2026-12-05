//! Global ids and cursors, in gqlize's default formats.
//!
//! - A global id is graphql-relay's: base64 of `"<Type>:<id>"`.
//! - A cursor is base64 of the JSON array `["<Connection>",<index>]`, with
//!   `index` the row's position in the whole ordered result.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

/// graphql-relay `toGlobalId`.
pub fn to_global_id(type_name: &str, id: &str) -> String {
    STANDARD.encode(format!("{type_name}:{id}"))
}

/// graphql-relay `fromGlobalId`: `(type, id)`, or `None` when the value is
/// not base64 of something with a `:` in it.
pub fn from_global_id(global: &str) -> Option<(String, String)> {
    let bytes = STANDARD.decode(global).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (ty, id) = text.split_once(':')?;
    Some((ty.to_string(), id.to_string()))
}

/// `relayCursorCodec().encode`.
pub fn encode_cursor(connection: &str, index: u64) -> String {
    let json = serde_json::to_string(&serde_json::json!([connection, index])).expect("json");
    STANDARD.encode(json)
}

/// `relayCursorCodec().decode`: the index, if `cursor` was minted by
/// `connection`.
pub fn decode_cursor(connection: &str, cursor: &str) -> Option<u64> {
    let bytes = STANDARD.decode(cursor).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let arr = v.as_array()?;
    if arr.len() != 2 || arr[0].as_str()? != connection {
        return None;
    }
    arr[1].as_u64()
}

/// A cursor's `(connection, index)`, decoded as leniently as gqlize does:
/// padding optional, the index an integer or a string `parseInt` accepts,
/// negatives allowed, extra elements ignored.
pub fn decode_cursor_any(cursor: &str) -> Option<(String, i64)> {
    let trimmed = cursor.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(trimmed)
        .ok()?;
    let ascii: Vec<u8> = bytes.into_iter().map(|b| b & 0x7f).collect();
    let v: serde_json::Value = serde_json::from_slice(&ascii).ok()?;
    let arr = v.as_array()?;
    let name = arr.first()?.as_str()?.to_string();
    let index = match arr.get(1)? {
        serde_json::Value::Number(n) => {
            let f = n.as_f64()?;
            if f.fract() != 0.0 {
                return None;
            }
            f as i64
        }
        serde_json::Value::String(s) => {
            let t = s.trim_start();
            let end = t
                .char_indices()
                .find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+'))))
                .map(|(i, _)| i)
                .unwrap_or(t.len());
            t[..end].parse().ok()?
        }
        _ => return None,
    };
    Some((name, index))
}

/// [`encode_cursor`] for any (possibly negative) index.
pub fn encode_cursor_i(connection: &str, index: i64) -> String {
    let json = serde_json::to_string(&serde_json::json!([connection, index])).expect("json");
    STANDARD.encode(json)
}

// ----- codecs (gqlize `options.id` / `options.cursor`) -----------------------

/// gqlize's `IdCodec`: how a primary or foreign key becomes a global id and
/// back. `decode` returns `None` for a value that is not one of its ids (it
/// never judges the type).
pub trait IdCodec: Send + Sync {
    /// Whether an id names its type (`false`: `node(id:)` cannot exist).
    fn carries_type(&self) -> bool {
        true
    }
    fn encode(&self, type_name: &str, id: &str) -> Result<String, String>;
    /// `(type, id)`; `expected` is the type the caller wants, when known.
    fn decode(&self, value: &str, expected: Option<&str>) -> Option<(String, String)>;
}

/// gqlize's `CursorCodec`.
pub trait CursorCodec: Send + Sync {
    fn encode(&self, connection: &str, index: i64) -> String;
    /// `(connection, index)`, or `None` for a value it does not recognise.
    fn decode(&self, value: &str) -> Option<(String, i64)>;
}

/// `relayIdCodec()`: graphql-relay's base64 `Type:id` (the default).
#[derive(Debug, Clone, Copy, Default)]
pub struct RelayIdCodec;

impl IdCodec for RelayIdCodec {
    fn encode(&self, type_name: &str, id: &str) -> Result<String, String> {
        Ok(to_global_id(type_name, id))
    }
    fn decode(&self, value: &str, _expected: Option<&str>) -> Option<(String, String)> {
        let (t, id) = from_global_id(value)?;
        if t.is_empty() || id.is_empty() {
            return None;
        }
        Some((t, id))
    }
}

/// `prefixIdCodec({prefixes, pad})`: `<prefix><id>`, the id zero-padded to
/// `pad` digits.
#[derive(Debug, Clone, Default)]
pub struct PrefixIdCodec {
    pub prefixes: indexmap::IndexMap<String, String>,
    pub pad: usize,
}

impl IdCodec for PrefixIdCodec {
    fn encode(&self, type_name: &str, id: &str) -> Result<String, String> {
        let prefix = self.prefixes.get(type_name).ok_or_else(|| {
            format!(
                "gqlize: prefixIdCodec has no prefix for type \"{type_name}\". Every model whose primary or foreign keys are exposed needs one, or its ids cannot be minted."
            )
        })?;
        let raw = if self.pad > 0 {
            format!("{id:0>width$}", width = self.pad)
        } else {
            id.to_string()
        };
        Ok(format!("{prefix}{raw}"))
    }
    fn decode(&self, value: &str, _expected: Option<&str>) -> Option<(String, String)> {
        // the longest prefix first
        let mut by_prefix: Vec<(&String, &String)> = self.prefixes.iter().collect();
        by_prefix.sort_by_key(|p| std::cmp::Reverse(p.1.len()));
        let (t, p) = by_prefix
            .into_iter()
            .find(|(_, p)| !p.is_empty() && value.starts_with(p.as_str()))?;
        let mut id = value[p.len()..].to_string();
        if id.is_empty() {
            return None;
        }
        if self.pad > 0 && id.chars().all(|c| c.is_ascii_digit()) {
            let trimmed = id.trim_start_matches('0');
            id = if trimmed.is_empty() {
                "0".into()
            } else {
                trimmed.to_string()
            };
        }
        Some((t.clone(), id))
    }
}

/// `rawIdCodec()`: the key itself (no type: `node(id:)` is omitted).
#[derive(Debug, Clone, Copy, Default)]
pub struct RawIdCodec;

impl IdCodec for RawIdCodec {
    fn carries_type(&self) -> bool {
        false
    }
    fn encode(&self, _type_name: &str, id: &str) -> Result<String, String> {
        Ok(id.to_string())
    }
    fn decode(&self, value: &str, expected: Option<&str>) -> Option<(String, String)> {
        Some((expected.unwrap_or_default().to_string(), value.to_string()))
    }
}

/// `relayCursorCodec()`: base64 `["Connection", index]` (the default).
#[derive(Debug, Clone, Copy, Default)]
pub struct RelayCursorCodec;

impl CursorCodec for RelayCursorCodec {
    fn encode(&self, connection: &str, index: i64) -> String {
        encode_cursor_i(connection, index)
    }
    fn decode(&self, value: &str) -> Option<(String, i64)> {
        decode_cursor_any(value)
    }
}

/// `plainCursorCodec()`: `Connection:index`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlainCursorCodec;

impl CursorCodec for PlainCursorCodec {
    fn encode(&self, connection: &str, index: i64) -> String {
        format!("{connection}:{index}")
    }
    fn decode(&self, value: &str) -> Option<(String, i64)> {
        let split = value.rfind(':')?;
        if split == 0 {
            return None;
        }
        let digits = &value[split + 1..];
        let ok = !digits.is_empty()
            && digits
                .trim_start_matches('-')
                .chars()
                .all(|c| c.is_ascii_digit())
            && digits.matches('-').count() <= 1
            && (!digits.contains('-') || digits.starts_with('-'));
        if !ok {
            return None;
        }
        Some((value[..split].to_string(), digits.parse().ok()?))
    }
}

/// `signedCursorCodec({secret, length})`: `Connection:index.<hmac>` (HMAC-SHA256,
/// hex, the first `length` characters).
#[derive(Debug, Clone)]
pub struct SignedCursorCodec {
    pub secret: String,
    pub length: usize,
}

impl SignedCursorCodec {
    pub fn new(secret: impl Into<String>) -> Result<Self, String> {
        let secret = secret.into();
        if secret.is_empty() {
            return Err("gqlize: signedCursorCodec requires a secret — an unsigned signature signs nothing.".into());
        }
        Ok(SignedCursorCodec { secret, length: 16 })
    }

    fn sign(&self, payload: &str) -> String {
        let mac = hmac_sha256(self.secret.as_bytes(), payload.as_bytes());
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        hex.chars().take(self.length).collect()
    }
}

/// HMAC-SHA256 (RFC 2104).
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let inner = Sha256::new()
        .chain_update(&ipad)
        .chain_update(message)
        .finalize();
    let outer = Sha256::new()
        .chain_update(&opad)
        .chain_update(inner)
        .finalize();
    outer.into()
}

impl CursorCodec for SignedCursorCodec {
    fn encode(&self, connection: &str, index: i64) -> String {
        let payload = format!("{connection}:{index}");
        format!("{payload}.{}", self.sign(&payload))
    }
    fn decode(&self, value: &str) -> Option<(String, i64)> {
        let split = value.rfind('.')?;
        if split == 0 {
            return None;
        }
        let payload = &value[..split];
        let supplied = &value[split + 1..];
        let expected = self.sign(payload);
        // constant-time comparison
        if supplied.len() != expected.len()
            || supplied
                .bytes()
                .zip(expected.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                != 0
        {
            return None;
        }
        let at = payload.rfind(':')?;
        if at == 0 {
            return None;
        }
        let t = payload[at + 1..].trim_start();
        let end = t
            .char_indices()
            .find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+'))))
            .map(|(i, _)| i)
            .unwrap_or(t.len());
        Some((payload[..at].to_string(), t[..end].parse().ok()?))
    }
}

/// `fallbackCursorCodec(next, ...previous)`: mints with `next`, reads any.
pub struct FallbackCursorCodec {
    pub next: std::sync::Arc<dyn CursorCodec>,
    pub previous: Vec<std::sync::Arc<dyn CursorCodec>>,
}

impl CursorCodec for FallbackCursorCodec {
    fn encode(&self, connection: &str, index: i64) -> String {
        self.next.encode(connection, index)
    }
    fn decode(&self, value: &str) -> Option<(String, i64)> {
        std::iter::once(&self.next)
            .chain(self.previous.iter())
            .find_map(|c| c.decode(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_the_goldens() {
        assert_eq!(to_global_id("Task", "1"), "VGFzazox");
        assert_eq!(
            from_global_id("SXRlbToy"),
            Some(("Item".into(), "2".into()))
        );
        assert_eq!(encode_cursor("Task", 0), "WyJUYXNrIiwwXQ==");
        assert_eq!(decode_cursor("Task", "WyJUYXNrIiwxXQ=="), Some(1));
        assert_eq!(decode_cursor("Item", "WyJUYXNrIiwxXQ=="), None);
        assert_eq!(from_global_id("not base64!"), None);
    }
}
