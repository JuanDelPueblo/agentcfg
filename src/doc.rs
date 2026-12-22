//! Edits single keys of a JSON, JSONC or TOML file and leaves the rest of the text alone.

use anyhow::{Context, Result, anyhow, bail};
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstObject, CstRootNode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike};

pub type KeyPath = Vec<String>;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Json,
    Toml,
}

pub enum Doc {
    Json(CstRootNode),
    Toml(Box<DocumentMut>),
}

impl Doc {
    pub fn parse(format: Format, text: &str) -> Result<Doc> {
        match format {
            Format::Json => {
                // Some CLIs leave an empty file behind before the first value exists.
                let text = if text.trim().is_empty() { "{}\n" } else { text };
                let root = CstRootNode::parse(text, &ParseOptions::default())?;
                if root.object_value().is_none() {
                    bail!("The file must contain a JSON object");
                }
                Ok(Doc::Json(root))
            }
            Format::Toml => Ok(Doc::Toml(Box::new(read_toml(text)?))),
        }
    }

    pub fn get(&self, path: &[String]) -> Option<Value> {
        let (last, parents) = path.split_last()?;
        match self {
            Doc::Json(root) => {
                let mut object = root.object_value()?;
                for key in parents {
                    object = object.object_value(key)?;
                }
                object.get(last)?.value()?.to_serde_value()
            }
            Doc::Toml(doc) => {
                let mut table: &dyn TableLike = doc.as_table();
                for key in parents {
                    table = table.get(key)?.as_table_like()?;
                }
                item_to_json(table.get(last)?).ok()
            }
        }
    }

    pub fn set(&mut self, path: &[String], value: &Value) -> Result<()> {
        let (last, parents) = path.split_last().context("The key is empty")?;
        match self {
            Doc::Json(root) => {
                let mut object = root.object_value_or_set();
                for key in parents {
                    object = object.object_value_or_set(key);
                }
                match object.get(last) {
                    Some(prop) => prop.set_value(to_cst(value)),
                    None => {
                        object.append(last, to_cst(value));
                    }
                }
            }
            Doc::Toml(doc) => {
                let mut table: &mut dyn TableLike = doc.as_table_mut();
                for key in parents {
                    if table.get(key).is_none_or(|item| !item.is_table_like()) {
                        let mut new = Table::new();
                        new.set_implicit(true);
                        table.insert(key, Item::Table(new));
                    }
                    table = table
                        .get_mut(key)
                        .and_then(Item::as_table_like_mut)
                        .context("The key isn't a table")?;
                }
                let mut new = json_to_toml(value)?;
                match table.get_mut(last) {
                    // The value is replaced in place, because `insert` drops the comment above the key.
                    Some(item) => {
                        if let Some(old) = item.as_value() {
                            *new.decor_mut() = old.decor().clone();
                        }
                        *item = Item::Value(new);
                    }
                    None => {
                        table.insert(last, Item::Value(new));
                    }
                }
            }
        }
        Ok(())
    }

    /// Removes a key, and then any parent tables that this leaves empty.
    pub fn remove(&mut self, path: &[String]) {
        match self {
            Doc::Json(root) => {
                if let Some(object) = root.object_value() {
                    remove_json(&object, path);
                }
            }
            Doc::Toml(doc) => remove_toml(doc.as_table_mut(), path),
        }
    }
}

impl std::fmt::Display for Doc {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let text = match self {
            Doc::Json(root) => root.to_string(),
            Doc::Toml(doc) => doc.to_string(),
        };
        f.write_str(&text)?;
        if !text.is_empty() && !text.ends_with('\n') {
            f.write_str("\n")?;
        }
        Ok(())
    }
}

fn remove_json(object: &CstObject, path: &[String]) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    let Some(prop) = object.get(first) else {
        return;
    };
    if rest.is_empty() {
        prop.remove();
    } else if let Some(child) = prop.object_value() {
        remove_json(&child, rest);
        if child.properties().is_empty() {
            prop.remove();
        }
    }
}

fn remove_toml(table: &mut dyn TableLike, path: &[String]) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        table.remove(first);
    } else if let Some(child) = table.get_mut(first).and_then(Item::as_table_like_mut) {
        remove_toml(child, rest);
        if child.is_empty() {
            table.remove(first);
        }
    }
}

fn to_cst(value: &Value) -> CstInputValue {
    match value {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => CstInputValue::Bool(*b),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => CstInputValue::String(s.clone()),
        Value::Array(a) => CstInputValue::Array(a.iter().map(to_cst).collect()),
        Value::Object(o) => {
            CstInputValue::Object(o.iter().map(|(k, v)| (k.clone(), to_cst(v))).collect())
        }
    }
}

pub fn parse_jsonc(text: &str) -> Result<Value> {
    Ok(CstRootNode::parse(text, &ParseOptions::default())?
        .to_serde_value()
        .unwrap_or(Value::Null))
}

/// The parser's own message quotes the line, which can hold a secret.
fn read_toml(text: &str) -> Result<DocumentMut> {
    text.parse::<DocumentMut>().map_err(|e| {
        let at = e.span().map_or(0, |span| span.start);
        let line = text.bytes().take(at).filter(|b| *b == b'\n').count() + 1;
        anyhow!("Line {line} isn't valid TOML")
    })
}

pub fn parse_toml(text: &str) -> Result<Value> {
    item_to_json(read_toml(text)?.as_item())
}

fn item_to_json(item: &Item) -> Result<Value> {
    match item {
        Item::None => bail!("The key has no value"),
        Item::Value(value) => value_to_json(value),
        Item::Table(table) => table_to_json(table),
        Item::ArrayOfTables(tables) => tables
            .iter()
            .map(|t| table_to_json(t))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
    }
}

fn table_to_json(table: &dyn TableLike) -> Result<Value> {
    let mut map = Map::new();
    for (key, item) in table.iter().filter(|(_, item)| !item.is_none()) {
        map.insert(key.to_string(), item_to_json(item)?);
    }
    Ok(Value::Object(map))
}

fn value_to_json(value: &toml_edit::Value) -> Result<Value> {
    use toml_edit::Value as T;
    Ok(match value {
        T::String(s) => Value::String(s.value().clone()),
        T::Integer(i) => (*i.value()).into(),
        T::Float(f) => serde_json::Number::from_f64(*f.value())
            .context("Infinity and NaN aren't supported")?
            .into(),
        T::Boolean(b) => Value::Bool(*b.value()),
        T::Datetime(_) => bail!("Dates aren't supported"),
        T::Array(a) => Value::Array(a.iter().map(value_to_json).collect::<Result<_>>()?),
        T::InlineTable(t) => table_to_json(t)?,
    })
}

fn json_to_toml(value: &Value) -> Result<toml_edit::Value> {
    Ok(match value {
        Value::Null => bail!("TOML files can't hold null"),
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().context("The number is too large")?.into(),
        },
        Value::String(s) => s.as_str().into(),
        Value::Array(a) => {
            let items = a.iter().map(json_to_toml).collect::<Result<Vec<_>>>()?;
            toml_edit::Value::Array(items.into_iter().collect())
        }
        Value::Object(o) => {
            let mut table = InlineTable::new();
            for (key, value) in o {
                table.insert(key, json_to_toml(value)?);
            }
            toml_edit::Value::InlineTable(table)
        }
    })
}

/// Lays `over` on top of `base`: objects merge by key, anything else is replaced.
pub fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                match base.get_mut(&key) {
                    Some(slot) => merge(slot, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, over) => *base = over,
    }
}

/// Splits a value into single keys. An array or an empty object counts as one value.
pub fn leaves(value: &Value) -> BTreeMap<KeyPath, Value> {
    fn walk(value: &Value, path: &mut KeyPath, out: &mut BTreeMap<KeyPath, Value>) {
        match value {
            Value::Object(map) if !map.is_empty() => {
                for (key, value) in map {
                    path.push(key.clone());
                    walk(value, path, out);
                    path.pop();
                }
            }
            _ if path.is_empty() => {}
            _ => {
                out.insert(path.clone(), value.clone());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(value, &mut Vec::new(), &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn path(p: &str) -> KeyPath {
        p.split('.').map(String::from).collect()
    }

    #[test]
    fn toml_edits_keep_comments_and_order() {
        let text = "# mine\nmodel = \"a\" # why\n\n[projects.\"/x\"]\ntrust_level = \"trusted\"\n";
        let mut doc = Doc::parse(Format::Toml, text).unwrap();
        doc.set(&path("model"), &json!("b")).unwrap();
        doc.set(&path("mcp_servers.gh.url"), &json!("https://x"))
            .unwrap();
        doc.set(&path("top"), &json!(true)).unwrap();
        let out = doc.to_string();
        assert!(out.contains("# mine\nmodel = \"b\" # why\n"), "{out}");
        assert!(
            out.contains("[projects.\"/x\"]\ntrust_level = \"trusted\""),
            "{out}"
        );
        assert!(
            out.contains("[mcp_servers.gh]\nurl = \"https://x\""),
            "{out}"
        );
        assert!(!out.contains("[mcp_servers]"), "{out}");
        let again = Doc::parse(Format::Toml, &out).unwrap();
        assert_eq!(again.get(&path("top")), Some(json!(true)));

        doc.remove(&path("mcp_servers.gh.url"));
        assert_eq!(doc.get(&path("mcp_servers")), None);
    }

    #[test]
    fn jsonc_edits_keep_comments() {
        let text = "{\n  // mine\n  \"model\": \"a\",\n  \"keep\": [1, 2], // also\n}\n";
        let mut doc = Doc::parse(Format::Json, text).unwrap();
        doc.set(&path("model"), &json!("b")).unwrap();
        doc.set(&path("mcp.servers.x"), &json!({"type": "local"}))
            .unwrap();
        let out = doc.to_string();
        assert!(out.contains("// mine") && out.contains("// also"), "{out}");
        assert_eq!(
            parse_jsonc(&out).unwrap(),
            json!({"model": "b", "keep": [1, 2], "mcp": {"servers": {"x": {"type": "local"}}}})
        );
        doc.remove(&path("mcp.servers.x.type"));
        assert_eq!(doc.get(&path("mcp")), None);
    }

    #[test]
    fn empty_json_file_is_an_empty_object() {
        let mut doc = Doc::parse(Format::Json, "").unwrap();
        doc.set(&path("a.b"), &json!("say \"hi\"\n")).unwrap();
        assert_eq!(
            parse_jsonc(&doc.to_string()).unwrap(),
            json!({"a": {"b": "say \"hi\"\n"}})
        );
        assert!(Doc::parse(Format::Json, "[]").is_err());
    }

    #[test]
    fn toml_arrays_of_tables_are_one_value() {
        let value = parse_toml("[[skills.config]]\nname = \"a\"\nenabled = false\n").unwrap();
        let all = leaves(&value);
        assert_eq!(all.len(), 1);
        let mut doc = Doc::parse(Format::Toml, "").unwrap();
        for (key, value) in &all {
            doc.set(key, value).unwrap();
        }
        assert_eq!(parse_toml(&doc.to_string()).unwrap(), value);
    }
}
