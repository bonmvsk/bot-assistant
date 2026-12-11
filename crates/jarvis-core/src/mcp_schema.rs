//! MCP tools describe their inputs with JSON Schema; Gemini function declarations
//! accept only an OpenAPI-style subset. This converts one into the other.

use serde_json::{Map, Value, json};

/// Result of converting a tool's input schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Converted {
    /// `None` when the tool takes no arguments.
    pub parameters: Option<Value>,
    /// Top-level properties that had to become JSON strings (free-form objects);
    /// their values must be parsed back before calling the tool.
    pub json_string_props: Vec<String>,
}

pub fn convert_input_schema(schema: &Value) -> Converted {
    let mut json_props = Vec::new();
    let props = schema["properties"].as_object();
    if props.is_none_or(|p| p.is_empty()) {
        return Converted {
            parameters: None,
            json_string_props: json_props,
        };
    }
    let props = props.unwrap();
    let mut out_props = Map::new();
    for (name, sub) in props {
        let (conv, was_free) = convert(sub, 0);
        if was_free {
            json_props.push(name.clone());
        }
        out_props.insert(name.clone(), conv);
    }
    let mut obj = Map::new();
    obj.insert("type".into(), json!("OBJECT"));
    obj.insert("properties".into(), Value::Object(out_props));
    if let Some(req) = schema["required"].as_array() {
        let req: Vec<Value> = req
            .iter()
            .filter(|r| r.as_str().is_some_and(|r| props.contains_key(r)))
            .cloned()
            .collect();
        if !req.is_empty() {
            obj.insert("required".into(), Value::Array(req));
        }
    }
    Converted {
        parameters: Some(Value::Object(obj)),
        json_string_props: json_props,
    }
}

/// Pick the effective schema out of anyOf/oneOf/type arrays (ignoring "null").
fn effective(s: &Value) -> (Value, Option<String>) {
    for key in ["anyOf", "oneOf"] {
        if let Some(alts) = s[key].as_array() {
            if let Some(alt) = alts.iter().find(|a| a["type"] != "null") {
                let mut merged = alt.clone();
                if merged.get("description").is_none() {
                    if let Some(d) = s.get("description") {
                        merged["description"] = d.clone();
                    }
                }
                return effective(&merged);
            }
        }
    }
    let ty = match &s["type"] {
        Value::String(t) => Some(t.clone()),
        Value::Array(ts) => ts
            .iter()
            .filter_map(|t| t.as_str())
            .find(|t| *t != "null")
            .map(str::to_string),
        _ => {
            if s.get("properties").is_some() {
                Some("object".into())
            } else if s.get("enum").is_some() || s.get("const").is_some() {
                Some("string".into())
            } else {
                None
            }
        }
    };
    (s.clone(), ty)
}

/// Returns (converted schema, was a free-form object turned into a JSON string).
fn convert(s: &Value, depth: usize) -> (Value, bool) {
    let (s, ty) = effective(s);
    let mut out = Map::new();
    let desc = s["description"].as_str().unwrap_or("").to_string();
    let mut free = false;
    match ty.as_deref() {
        Some("string") => {
            out.insert("type".into(), json!("STRING"));
            let values: Option<Vec<Value>> = s["enum"]
                .as_array()
                .map(|e| e.iter().filter(|v| v.is_string()).cloned().collect())
                .or_else(|| s["const"].as_str().map(|c| vec![json!(c)]));
            if let Some(v) = values.filter(|v| !v.is_empty()) {
                out.insert("enum".into(), Value::Array(v));
            }
        }
        Some("integer") => {
            out.insert("type".into(), json!("INTEGER"));
        }
        Some("number") => {
            out.insert("type".into(), json!("NUMBER"));
        }
        Some("boolean") => {
            out.insert("type".into(), json!("BOOLEAN"));
        }
        Some("array") => {
            out.insert("type".into(), json!("ARRAY"));
            let (items, _) = if s.get("items").is_some_and(|i| i.is_object()) {
                convert(&s["items"], depth + 1)
            } else {
                (json!({"type": "STRING"}), false)
            };
            out.insert("items".into(), items);
        }
        Some("object") if depth < 4 && s["properties"].as_object().is_some_and(|p| !p.is_empty()) => {
            out.insert("type".into(), json!("OBJECT"));
            let mut props = Map::new();
            let src = s["properties"].as_object().unwrap();
            for (k, v) in src {
                props.insert(k.clone(), convert(v, depth + 1).0);
            }
            out.insert("properties".into(), Value::Object(props));
            if let Some(req) = s["required"].as_array() {
                let req: Vec<Value> = req
                    .iter()
                    .filter(|r| r.as_str().is_some_and(|r| src.contains_key(r)))
                    .cloned()
                    .collect();
                if !req.is_empty() {
                    out.insert("required".into(), Value::Array(req));
                }
            }
        }
        // Free-form object (no properties) or unknown type: Gemini rejects empty OBJECTs,
        // so pass it as a JSON string and parse it back before calling the tool.
        _ => {
            out.insert("type".into(), json!("STRING"));
            free = true;
        }
    }
    let mut d = desc;
    if free {
        d = format!("{} (ใส่เป็นข้อความ JSON)", d).trim().to_string();
    }
    if !d.is_empty() {
        out.insert("description".into(), json!(d));
    }
    (Value::Object(out), free)
}

/// Undo the free-form-object → string conversion on the model's arguments.
pub fn restore_args(args: &Value, json_string_props: &[String]) -> Value {
    let mut args = if args.is_object() { args.clone() } else { json!({}) };
    for p in json_string_props {
        if let Some(Value::String(s)) = args.get(p) {
            if let Ok(v) = serde_json::from_str::<Value>(s) {
                args[p] = v;
            }
        }
    }
    args
}

/// Gemini function names: letters, digits, `_`; must start with a letter; ≤ 64 chars.
pub fn function_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
            .collect()
    };
    let mut n = format!("mcp_{}_{}", clean(server), clean(tool));
    n.truncate(64);
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_common_shapes() {
        let s = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "who"},
                "count": {"type": ["integer", "null"]},
                "mode": {"enum": ["a", "b"]},
                "tags": {"type": "array", "items": {"type": "string"}},
                "opt": {"anyOf": [{"type": "number"}, {"type": "null"}], "description": "x"},
                "meta": {"type": "object", "additionalProperties": true},
                "nested": {"type": "object", "properties": {"k": {"type": "boolean"}}, "required": ["k", "ghost"]}
            },
            "required": ["name", "missing"],
            "additionalProperties": false,
            "$schema": "http://json-schema.org/draft-07/schema#"
        });
        let c = convert_input_schema(&s);
        let p = c.parameters.unwrap();
        assert_eq!(p["type"], "OBJECT");
        assert_eq!(p["required"], json!(["name"]));
        let props = &p["properties"];
        assert_eq!(props["name"], json!({"type": "STRING", "description": "who"}));
        assert_eq!(props["count"]["type"], "INTEGER");
        assert_eq!(props["mode"], json!({"type": "STRING", "enum": ["a", "b"]}));
        assert_eq!(props["tags"]["items"]["type"], "STRING");
        assert_eq!(props["opt"], json!({"type": "NUMBER", "description": "x"}));
        assert_eq!(props["meta"]["type"], "STRING");
        assert_eq!(props["nested"]["required"], json!(["k"]));
        assert_eq!(c.json_string_props, vec!["meta".to_string()]);
        assert!(p.get("additionalProperties").is_none());
    }

    #[test]
    fn no_args_means_no_parameters() {
        assert_eq!(convert_input_schema(&json!({"type": "object"})).parameters, None);
        assert_eq!(convert_input_schema(&json!({"type": "object", "properties": {}})).parameters, None);
    }

    #[test]
    fn restores_json_string_args() {
        let a = restore_args(&json!({"meta": "{\"a\":1}", "x": "y"}), &["meta".into()]);
        assert_eq!(a, json!({"meta": {"a": 1}, "x": "y"}));
    }

    #[test]
    fn function_names_are_valid() {
        assert_eq!(function_name("Home Assistant", "HassTurnOn"), "mcp_home_assistant_hassturnon");
        assert!(function_name("x", &"y".repeat(100)).len() <= 64);
    }
}
