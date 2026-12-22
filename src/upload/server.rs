//! Translates MCP servers from the format of a harness, and keeps secrets out of the config repo.

use crate::config::Harness;
use crate::doc::{KeyPath, leaves};
use crate::preview::clean;
use crate::secrets::Secrets;
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The last check before anything is shown or sent. It looks only at new lines, because the repo
/// may already contain something that looks like a secret.
pub fn check_for_secrets(
    file: &str,
    old: Option<&[u8]>,
    new: &[u8],
    secrets: &Secrets,
) -> Result<()> {
    let (old, new) = (
        String::from_utf8_lossy(old.unwrap_or_default()),
        String::from_utf8_lossy(new),
    );
    let known: BTreeSet<&str> = old.lines().collect();
    for line in new.lines().filter(|line| !known.contains(line)) {
        if let Some(problem) = secret_problem(line, secrets) {
            bail!(
                "Couldn't upload {}, because it {problem}. Remove it and try again.",
                clean(file)
            );
        }
    }
    Ok(())
}

pub fn secret_problem(text: &str, secrets: &Secrets) -> Option<String> {
    if let Some(name) = secrets.found_in(text) {
        return Some(format!("contains the value of {name} from secrets.env"));
    }
    looks_secret(text).then(|| "contains what looks like a password or token".to_string())
}

/// Recognizes the tokens of common services, private keys, and passwords inside URLs.
fn looks_secret(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_live_",
        "rk_live_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xapp-",
        "AKIA",
        "ASIA",
        "AIza",
        "ya29.",
        "npm_",
        "pypi-",
        "hf_",
        "lin_api_",
        "ntn_",
        "ATATT",
        "dop_v1_",
        "SG.",
        "eyJ",
    ];
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY") {
        return true;
    }
    let part_of_token = |c: char| c.is_ascii_alphanumeric() || "_-.".contains(c);
    let mut words = text.split(|c: char| !part_of_token(c));
    if words.any(|word| {
        let digits = word.bytes().filter(u8::is_ascii_digit).count();
        word.len() >= 20 && digits >= 2 && PREFIXES.iter().any(|prefix| word.starts_with(prefix))
    }) {
        return true;
    }
    text.split([' ', '"', '\'', '`', '<', '>', '(', ')'])
        .any(|word| {
            let Some((_, rest)) = word.split_once("://") else {
                return false;
            };
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            let login = host
                .rsplit_once('@')
                .and_then(|(login, _)| login.split_once(':'));
            let query = rest
                .split_once('?')
                .map(|(_, query)| query)
                .unwrap_or_default();
            login.is_some_and(|(_, password)| !password.is_empty() && !password.contains('$'))
                || query
                    .split('&')
                    .filter_map(|pair| pair.split_once('='))
                    .any(|(name, value)| {
                        is_secret_name(name) && value.len() >= 8 && !value.contains('$')
                    })
        })
}

/// Whether a setting, header or variable with this name usually holds a secret.
pub fn is_secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace('-', "_");
    // These hold the path of a program that prints a secret, or a number.
    if name.ends_with("helper") || name.contains("tokens") || name.contains("token_limit") {
        return false;
    }
    [
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "apikey",
        "api_key",
        "access_key",
        "private_key",
        "authorization",
    ]
    .iter()
    .any(|word| name.contains(word))
        || name.ends_with("_key")
        || name.ends_with("_pat")
        || name == "key"
        || name == "auth"
}

/// An MCP server in a form that every harness shares.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Server {
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    /// Options that `mcp.json` has no place for.
    pub extra: BTreeMap<KeyPath, Value>,
}

impl Server {
    pub fn read(agent: Harness, value: &Value) -> Option<Server> {
        let mut map = value.as_object()?.clone();
        let mut take = |name: &str| map.shift_remove(name);
        let text = |value: Option<Value>| value.and_then(|v| v.as_str().map(String::from));
        let list = |value: Option<Value>| -> Vec<String> {
            value
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default()
        };
        let table = |value: Option<Value>| -> BTreeMap<String, String> {
            value
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default()
        };
        let mut server = Server::default();
        if agent == Harness::Opencode {
            let mut words = list(take("command")).into_iter();
            server.command = words.next();
            server.args = words.collect();
            server.env = table(take("environment"));
        } else {
            server.command = text(take("command"));
            server.args = list(take("args"));
            server.env = table(take("env"));
        }
        server.url = text(take("serverUrl")).or_else(|| text(take("url")));
        let headers = if agent == Harness::Codex {
            "http_headers"
        } else {
            "headers"
        };
        server.headers = table(take(headers));
        match take("type") {
            Some(Value::String(kind))
                if ["stdio", "http", "streamable-http", "local", "remote"].contains(&&*kind) => {}
            Some(kind) => {
                server.extra.insert(vec!["type".into()], kind);
            }
            None => {}
        }
        if agent == Harness::Opencode {
            let values = server.args.iter_mut().chain(server.env.values_mut());
            for value in values
                .chain(server.headers.values_mut())
                .chain(&mut server.url)
            {
                *value = value.replace("{env:", "${");
            }
        }
        // Codex stores the tools that were approved on this machine here.
        map.shift_remove("tools");
        for name in ["disabled", "enabled"] {
            if map.get(name) == Some(&Value::Bool(name == "enabled")) {
                map.shift_remove(name);
            }
        }
        server.extra.extend(leaves(&Value::Object(map)));
        (server.command.is_some() != server.url.is_some()).then_some(server)
    }

    pub fn standard(&self) -> Value {
        let mut out = Map::new();
        if let Some(command) = &self.command {
            out.insert("command".into(), json!(command));
            if !self.args.is_empty() {
                out.insert("args".into(), json!(self.args));
            }
            if !self.env.is_empty() {
                out.insert("env".into(), json!(self.env));
            }
        }
        if let Some(url) = &self.url {
            out.insert("url".into(), json!(url));
            if !self.headers.is_empty() {
                out.insert("headers".into(), json!(self.headers));
            }
        }
        Value::Object(out)
    }

    pub fn describe(&self) -> String {
        match (&self.command, &self.url) {
            (Some(command), _) => {
                let words: Vec<&str> = std::iter::once(command)
                    .chain(&self.args)
                    .map(String::as_str)
                    .collect();
                words.join(" ")
            }
            (_, Some(url)) => url.clone(),
            _ => String::new(),
        }
    }
}

/// Moves secrets out of a server. Collects what has to be saved on this machine.
pub struct Protector<'a> {
    pub server: &'a str,
    pub known: &'a Secrets,
    pub new: Vec<(String, String)>,
}

impl Protector<'_> {
    pub fn plain(&self, value: &str) -> String {
        self.known.to_references(value)
    }

    pub fn named(&mut self, name: &str, value: &str, header: bool) -> String {
        let value = self.plain(value);
        if value.contains("${") || value.is_empty() {
            return value;
        }
        if !is_secret_name(name) && !looks_secret(&value) {
            return value;
        }
        // The word before a token, as in "Bearer abc", is not a secret.
        let (scheme, secret) = match value.split_once(' ') {
            Some((scheme, rest)) if header && scheme.chars().all(char::is_alphabetic) => {
                (format!("{scheme} "), rest.trim_start().to_string())
            }
            _ => (String::new(), value.clone()),
        };
        let clean_name = |text: &str| -> String {
            let upper = text.to_ascii_uppercase();
            upper
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect()
        };
        let wanted = match (header, name.eq_ignore_ascii_case("authorization")) {
            (true, true) => format!("{}_TOKEN", clean_name(self.server)),
            (true, false) => format!("{}_{}", clean_name(self.server), clean_name(name)),
            _ => clean_name(name),
        };
        let wanted = if wanted.starts_with(|c: char| c.is_ascii_digit()) {
            format!("MCP_{wanted}")
        } else {
            wanted
        };
        let taken = |name: &str, new: &[(String, String)]| {
            let earlier = new
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, value)| value.as_str());
            earlier
                .or(self.known.get(name))
                .is_some_and(|value| value != secret)
        };
        let mut candidates = vec![
            wanted.clone(),
            format!("{}_{wanted}", clean_name(self.server)),
        ];
        candidates.extend((2..100).map(|number| format!("{wanted}_{number}")));
        let chosen = candidates
            .into_iter()
            .find(|name| !taken(name, &self.new))
            .unwrap_or(wanted);
        let saved = self.known.get(&chosen).is_some() || self.new.iter().any(|(n, _)| *n == chosen);
        if !saved {
            self.new.push((chosen.clone(), secret));
        }
        format!("{scheme}${{{chosen}}}")
    }

    pub fn server(&mut self, server: &mut Server) {
        for value in server
            .command
            .iter_mut()
            .chain(&mut server.args)
            .chain(&mut server.url)
        {
            *value = self.plain(value);
        }
        for (name, value) in &mut server.env {
            *value = self.named(name, value, false);
        }
        for (name, value) in &mut server.headers {
            *value = self.named(name, value, true);
        }
    }
}

/// Returns the names of the variables that a value refers to and that have no default.
pub fn references(value: &Value) -> BTreeSet<String> {
    let mut missing = BTreeSet::new();
    let _ = Secrets::default().fill(&mut value.clone(), &mut missing);
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_secrets() {
        for text in [
            "token ghp_abcdefghijklmnop1234567890",
            "[\"--key\",\"sk-proj-abc123def456ghi789\"]",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "https://me:hunter2@example.com/x",
            "https://x.example/mcp?api_key=abcdef123",
        ] {
            assert!(looks_secret(text), "{text}");
        }
        for text in [
            "ask-questions-about-the-task-list-2024",
            "sk-learn is a library",
            "https://example.com/mcp?mode=fast&token=${T}",
            "ssh://git@github.com:22/x",
            "npm_config_registry",
            "8f14e45fceea167a5a36dedd4bea2543",
        ] {
            assert!(!looks_secret(text), "{text}");
        }
        for name in [
            "GITHUB_TOKEN",
            "apiKey",
            "X-Api-Key",
            "Authorization",
            "db_password",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(is_secret_name(name), "{name}");
        }
        for name in [
            "apiKeyHelper",
            "maxTokens",
            "model_auto_compact_token_limit",
            "keybindings",
            "author",
            "MODE",
        ] {
            assert!(!is_secret_name(name), "{name}");
        }
    }

    #[test]
    fn server_secrets_get_names() {
        let mut known = Secrets::default();
        known.insert("SHARED".into(), "shared-value-1".into());
        known.insert("API_KEY".into(), "other".into());
        let mut protector = Protector {
            server: "my-srv",
            known: &known,
            new: Vec::new(),
        };
        let mut server = Server {
            command: Some("run".into()),
            args: vec!["--x=shared-value-1".into()],
            env: [("API_KEY", "abc"), ("MODE", "fast"), ("T", "${ALREADY}")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into(),
            headers: [("Authorization", "Bearer tok"), ("X-Api-Key", "k 1")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into(),
            ..Server::default()
        };
        protector.server(&mut server);
        assert_eq!(server.args, ["--x=${SHARED}"]);
        assert_eq!(server.env["API_KEY"], "${MY_SRV_API_KEY}");
        assert_eq!(server.env["MODE"], "fast");
        assert_eq!(server.env["T"], "${ALREADY}");
        assert_eq!(server.headers["Authorization"], "Bearer ${MY_SRV_TOKEN}");
        let new: Vec<&str> = protector
            .new
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(new, ["MY_SRV_API_KEY", "MY_SRV_TOKEN", "MY_SRV_X_API_KEY"]);
    }
}
