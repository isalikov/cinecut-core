//! A checker of JSON Schema 2020-12 for the keywords `docs/schema/project.schema.json` uses, so
//! the tests need no dependency: `$ref` (to `#/$defs/…`), `type`, `properties`, `required`,
//! `additionalProperties`, `items`, `prefixItems`, `minItems`, `maxItems`, `enum`, `const`,
//! `minimum`, `maximum`, `oneOf`, `allOf`, `if`/`then` and the schemas `true` and `false`.
//! Any other keyword fails, so the schema cannot use one this does not check.

#![allow(dead_code, reason = "each test uses a part")]

use serde_json::Value;

/// Keywords that only describe.
const NOTES: &[&str] = &["$schema", "$id", "$defs", "title", "description"];

/// The schema, from the directory of any crate of the workspace.
pub fn schema(manifest_dir: &str) -> Value {
    let path = std::path::Path::new(manifest_dir).join("../../docs/schema/project.schema.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The first place where `v` does not hold to `root`, or `None` when it does.
pub fn check(root: &Value, v: &Value) -> Option<String> {
    at(root, root, v, "")
}

fn at(root: &Value, s: &Value, v: &Value, path: &str) -> Option<String> {
    let s = match s {
        Value::Bool(true) => return None,
        Value::Bool(false) => return Some(format!("{path}: not allowed here")),
        Value::Object(s) => s,
        other => return Some(format!("{path}: the schema {other} is not a schema")),
    };
    let here = || if path.is_empty() { "/" } else { path };
    for (k, x) in s {
        let fail = match k.as_str() {
            k if NOTES.contains(&k) => None,
            "$ref" => {
                let name = x.as_str().and_then(|r| r.strip_prefix("#/$defs/"));
                match name.and_then(|n| root["$defs"].get(n)) {
                    Some(d) => at(root, d, v, path),
                    None => Some(format!("{path}: unknown $ref {x}")),
                }
            }
            "type" => {
                let ok = match x {
                    Value::Array(t) => t.iter().any(|t| is(v, t)),
                    t => is(v, t),
                };
                (!ok).then(|| format!("{}: {v} is not of type {x}", here()))
            }
            "const" => (v != x).then(|| format!("{}: {v} is not {x}", here())),
            "enum" => (!x.as_array().is_some_and(|e| e.contains(v)))
                .then(|| format!("{}: {v} is not one of {x}", here())),
            "minimum" => match (v.as_f64(), x.as_f64()) {
                (Some(n), Some(m)) if n < m => Some(format!("{}: {v} is below {x}", here())),
                _ => None,
            },
            "maximum" => match (v.as_f64(), x.as_f64()) {
                (Some(n), Some(m)) if n > m => Some(format!("{}: {v} is above {x}", here())),
                _ => None,
            },
            "minItems" | "maxItems" => match (v.as_array(), x.as_u64()) {
                (Some(a), Some(n)) => {
                    let n = n as usize;
                    let bad = if k == "minItems" {
                        a.len() < n
                    } else {
                        a.len() > n
                    };
                    bad.then(|| format!("{}: {} items, {k} {n}", here(), a.len()))
                }
                _ => None,
            },
            "required" => v.as_object().and_then(|o| {
                (x.as_array().into_iter().flatten())
                    .filter_map(Value::as_str)
                    .find(|r| !o.contains_key(*r))
                    .map(|r| format!("{}: '{r}' is missing", here()))
            }),
            "properties" => v.as_object().and_then(|o| {
                o.iter().find_map(|(name, val)| {
                    (x.get(name)).and_then(|p| at(root, p, val, &format!("{path}/{name}")))
                })
            }),
            "additionalProperties" => v.as_object().and_then(|o| {
                let known = s.get("properties");
                o.iter()
                    .filter(|(name, _)| known.and_then(|p| p.get(name.as_str())).is_none())
                    .find_map(|(name, val)| {
                        let p = format!("{path}/{name}");
                        at(root, x, val, &p).map(|e| match x {
                            Value::Bool(false) => format!("{p}: a field the schema does not know"),
                            _ => e,
                        })
                    })
            }),
            "prefixItems" => v.as_array().and_then(|a| {
                (x.as_array().into_iter().flatten())
                    .zip(a)
                    .enumerate()
                    .find_map(|(i, (p, val))| at(root, p, val, &format!("{path}/{i}")))
            }),
            "items" => v.as_array().and_then(|a| {
                let skip = s
                    .get("prefixItems")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (a.iter().enumerate().skip(skip))
                    .find_map(|(i, val)| at(root, x, val, &format!("{path}/{i}")))
            }),
            "allOf" => (x.as_array().into_iter().flatten()).find_map(|p| at(root, p, v, path)),
            "oneOf" => {
                let all: Vec<Option<String>> = (x.as_array().into_iter().flatten())
                    .map(|p| at(root, p, v, path))
                    .collect();
                match all.iter().filter(|e| e.is_none()).count() {
                    1 => None,
                    0 => Some(format!(
                        "{}: none of oneOf matches ({})",
                        here(),
                        all.into_iter().flatten().collect::<Vec<_>>().join("; ")
                    )),
                    n => Some(format!("{}: {n} of oneOf match", here())),
                }
            }
            "if" => match at(root, x, v, path) {
                None => s.get("then").and_then(|t| at(root, t, v, path)),
                Some(_) => None,
            },
            "then" => None,
            other => Some(format!(
                "{path}: the checker does not know the keyword {other}"
            )),
        };
        if fail.is_some() {
            return fail;
        }
    }
    None
}

fn is(v: &Value, t: &Value) -> bool {
    match t.as_str() {
        Some("object") => v.is_object(),
        Some("array") => v.is_array(),
        Some("string") => v.is_string(),
        Some("integer") => v.is_i64() || v.is_u64(),
        Some("number") => v.is_number(),
        Some("boolean") => v.is_boolean(),
        Some("null") => v.is_null(),
        _ => false,
    }
}
