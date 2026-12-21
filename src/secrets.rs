//! Fills `${NAME}` references from this machine's `secrets.env`.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Default)]
pub struct Secrets {
    values: BTreeMap<String, String>,
}

impl Secrets {
    pub fn load(file: &Path) -> Result<Self> {
        match std::fs::read_to_string(file) {
            Ok(text) => {
                Self::parse(&text).with_context(|| format!("Couldn't read {}", file.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Secrets::default()),
            Err(e) => Err(e).with_context(|| file.display().to_string()),
        }
    }

    fn parse(text: &str) -> Result<Self> {
        let mut values = BTreeMap::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            // The line itself stays out of the message: it may hold a secret.
            let (name, value) = line
                .split_once('=')
                .filter(|(name, _)| is_name(name.trim()))
                .with_context(|| format!("Line {} isn't in the form NAME=value", number + 1))?;
            let value = value.trim();
            let quoted = ['"', '\'']
                .iter()
                .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q));
            values.insert(name.trim().to_string(), quoted.unwrap_or(value).to_string());
        }
        Ok(Secrets { values })
    }

    /// Expands every string in the value, and collects the names that are not set in `missing`.
    pub fn fill(&self, value: &mut Value, missing: &mut BTreeSet<String>) -> Result<()> {
        match value {
            Value::String(text) => *text = self.expand(text, missing)?,
            Value::Array(items) => {
                for item in items {
                    self.fill(item, missing)?;
                }
            }
            Value::Object(map) => {
                for item in map.values_mut() {
                    self.fill(item, missing)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Supports `${NAME}`, `${env:NAME}` and `${NAME:-default}`.
    fn expand(&self, text: &str, missing: &mut BTreeSet<String>) -> Result<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let body = &rest[start + 2..];
            let end = body.find('}').context("A `${` has no closing `}`")?;
            let body_text = &body[..end];
            rest = &body[end + 1..];
            let (name, default) = match body_text.split_once(":-") {
                Some((name, default)) => (name, Some(default)),
                None => (body_text.strip_prefix("env:").unwrap_or(body_text), None),
            };
            if !is_name(name) {
                bail!("`${{{body_text}}}` isn't a valid variable name");
            }
            match self.values.get(name).filter(|v| !v.is_empty()) {
                Some(value) => out.push_str(value),
                None => match default {
                    Some(default) => out.push_str(default),
                    None => {
                        missing.insert(name.to_string());
                    }
                },
            }
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Replaces secret values with `***` in text that is meant for a terminal.
    pub fn redact(&self, text: &str) -> String {
        let mut values: Vec<String> = Vec::new();
        for value in self.values.values().filter(|v| v.len() >= 4) {
            // The value looks different inside JSON when it has quotes or backslashes.
            let json = Value::from(value.as_str()).to_string();
            values.push(json[1..json.len() - 1].to_string());
            values.push(value.clone());
        }
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        values
            .iter()
            .fold(text.to_string(), |text, value| text.replace(value, "***"))
    }
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_references() {
        let secrets =
            Secrets::parse("# c\nA=one\nexport B=\"two words\"\nC='x=y'\nEMPTY=\n").unwrap();
        let mut missing = BTreeSet::new();
        let mut ok = |text: &str| secrets.expand(text, &mut missing).unwrap();
        assert_eq!(ok("Bearer ${A}"), "Bearer one");
        assert_eq!(ok("${env:B}/${C}"), "two words/x=y");
        assert_eq!(ok("${NOPE:-dflt} $A"), "dflt $A");
        assert_eq!(ok("${EMPTY}${NOPE}"), "");
        assert_eq!(missing.into_iter().collect::<Vec<_>>(), ["EMPTY", "NOPE"]);
    }

    #[test]
    fn redacts_plain_and_escaped() {
        let secrets = Secrets::parse("A=pa\"ss\\word\nB=pa\"ss\n").unwrap();
        let shown = secrets.redact("pa\"ss\\word {\"k\":\"pa\\\"ss\\\\word\"}");
        assert_eq!(shown, "*** {\"k\":\"***\"}");
    }

    #[test]
    fn rejects_bad_input_without_echoing_it() {
        let error = Secrets::parse("A=1\nhunter2\n").err().unwrap().to_string();
        assert!(error.contains("Line 2") && !error.contains("hunter2"));
        let secrets = Secrets::default();
        assert!(secrets.expand("${a b}", &mut BTreeSet::new()).is_err());
        assert!(secrets.expand("${A", &mut BTreeSet::new()).is_err());
    }
}
