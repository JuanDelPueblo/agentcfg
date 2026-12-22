//! Translates MCP servers from the format of a harness, and moves their secrets out.

use super::secret::{
    has_scheme, is_harmless, is_reference, is_secret_name, looks_random, looks_secret,
};
use crate::config::Harness;
use crate::doc::{KeyPath, leaves};
use crate::secrets::Secrets;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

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
    /// Fails if a part has an unexpected type, because the upload would leave that part out.
    pub fn read(agent: Harness, value: &Value) -> Result<Server> {
        let mut map = value.as_object().context("It must be an object.")?.clone();
        let mut take = |name: &str| map.shift_remove(name);
        fn part<T: serde::de::DeserializeOwned + Default>(
            name: &str,
            value: Option<Value>,
        ) -> Result<T> {
            let Some(value) = value else {
                return Ok(T::default());
            };
            serde_json::from_value(value)
                .ok()
                .with_context(|| format!("Its `{name}` must be text."))
        }
        let mut server = Server::default();
        if agent == Harness::Opencode {
            let mut words = part::<Vec<String>>("command", take("command"))?.into_iter();
            server.command = words.next();
            server.args = words.collect();
            server.env = part("environment", take("environment"))?;
        } else {
            server.command = part("command", take("command"))?;
            server.args = part("args", take("args"))?;
            server.env = part("env", take("env"))?;
        }
        let url: Option<String> = part("url", take("url"))?;
        server.url = part::<Option<String>>("serverUrl", take("serverUrl"))?.or(url);
        let headers = if agent == Harness::Codex {
            "http_headers"
        } else {
            "headers"
        };
        server.headers = part(headers, take(headers))?;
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
        let extra = Value::Object(map);
        server.extra.extend(leaves(&extra));
        if server.command.is_some() == server.url.is_some() {
            bail!("It needs either a command or a URL.");
        }
        Ok(server)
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

/// Secrets that the items of one upload move out of the repo, by name. Two servers often use the same
/// variable with different values, so a name belongs to one value only.
pub type Names = RefCell<BTreeMap<String, String>>;

/// Replaces what depends on this machine in the values of one MCP server.
pub struct Protector<'a> {
    pub server: &'a str,
    pub known: &'a Secrets,
    pub names: &'a Names,
    /// Names that the repo already uses. Another server may expect another value there.
    pub reserved: &'a BTreeSet<String>,
    /// Names that this server already refers to in the repo.
    pub used: BTreeSet<String>,
    /// The folder of the hook scripts on this machine.
    pub hooks: String,
    /// The secrets of this server that are not in `secrets.env` yet.
    pub new: Vec<(String, String)>,
    pub problem: Option<String>,
    /// Names in `secrets.env` whose value was changed in a harness file instead.
    pub rotated: Vec<String>,
}

impl Protector<'_> {
    /// When the repo only has a reference here, the new value belongs in `secrets.env` and the
    /// reference stays. Another name would break the server on every other machine.
    fn rotated(&mut self, repo: Option<&str>, new: &str) -> bool {
        let Some(repo) = repo else { return false };
        let parts = repo.split_once("${").and_then(|(before, rest)| {
            let (name, after) = rest.split_once('}')?;
            (!after.contains("${") && !name.contains(":-")).then_some((before, name, after))
        });
        let Some((before, name, after)) = parts else {
            return false;
        };
        let same = new.len() > before.len() + after.len()
            && new.starts_with(before)
            && new.ends_with(after);
        if same && name != "AGENTCFG_HOOKS" {
            self.rotated.push(name.to_string());
        }
        same && name != "AGENTCFG_HOOKS"
    }

    pub fn plain(&self, value: &str) -> String {
        let value = value.replace(&self.hooks, "${AGENTCFG_HOOKS}");
        self.known.to_references(&value, &self.used)
    }

    /// Gives a secret a name, and returns the reference to it.
    fn move_out(&mut self, wanted: &str, secret: &str) -> String {
        if secret.contains("${") || secret.contains('\n') {
            self.problem = Some(format!(
                "Set {wanted} in secrets.env and use ${{{wanted}}} here first."
            ));
        }
        let taken = |name: &String| {
            let names = self.names.borrow();
            let value = names.get(name).map(String::as_str).or(self.known.get(name));
            value.map_or(self.reserved.contains(name), |value| value != secret)
        };
        let server = upper(self.server);
        let mut candidates = vec![wanted.to_string(), format!("{server}_{wanted}")];
        candidates.extend((2..1000).map(|number| format!("{server}_{wanted}_{number}")));
        let name = candidates.into_iter().find(|name| !taken(name));
        let name = name.unwrap_or_else(|| wanted.to_string());
        if self.known.get(&name).is_none() && !self.new.iter().any(|(known, _)| *known == name) {
            self.names
                .borrow_mut()
                .insert(name.clone(), secret.to_string());
            self.new.push((name.clone(), secret.to_string()));
        }
        format!("${{{name}}}")
    }

    /// `repo` is the text that the repo has for this value.
    pub fn env(&mut self, name: &str, repo: Option<&str>, value: &str) -> String {
        if self.rotated(repo, value) {
            return repo.unwrap_or_default().to_string();
        }
        let value = self.plain(value);
        if value.is_empty() || is_reference(&value) {
            return value;
        }
        // A random id is public when the name says so, as in TEAM_ID.
        let id = name.to_ascii_lowercase().ends_with("id");
        let secret = (is_secret_name(name) && !is_harmless(&value)) || has_scheme(&value);
        if secret || looks_secret(&value) || (looks_random(&value) && !id) {
            return self.move_out(&upper(name), &value);
        }
        value
    }

    /// Every header counts as secret, except for a few that never are.
    pub fn header(&mut self, name: &str, repo: Option<&str>, value: &str) -> String {
        if self.rotated(repo, value) {
            return repo.unwrap_or_default().to_string();
        }
        let value = self.plain(value);
        let lower = name.to_ascii_lowercase();
        let harmless = [
            "accept",
            "accept-language",
            "content-type",
            "user-agent",
            "cache-control",
            "origin",
        ];
        if value.is_empty()
            || is_reference(&value)
            || harmless.contains(&&*lower)
            || lower.ends_with("-version")
            || lower.starts_with("x-mcp-")
            || is_harmless(&value)
            || value.len() < 6 && value.chars().all(|c| c.is_ascii_digit())
        {
            return value;
        }
        let server = upper(self.server);
        if lower != "authorization" {
            return self.move_out(&format!("{server}_{}", upper(name)), &value);
        }
        // The word before a token, as in "Bearer abc", is not a secret.
        match value.split_once(' ') {
            Some((scheme, secret)) if scheme.chars().all(char::is_alphabetic) => {
                let reference = self.move_out(&format!("{server}_TOKEN"), secret.trim_start());
                format!("{scheme} {reference}")
            }
            _ => self.move_out(&format!("{server}_TOKEN"), &value),
        }
    }

    /// `before` is the argument in front, because `--token abc` has its name there.
    pub fn arg(&mut self, before: Option<&str>, arg: &str) -> String {
        let arg = self.plain(arg);
        if arg.is_empty() || is_reference(&arg) {
            return arg;
        }
        let flag = before.unwrap_or_default();
        if ["-H", "--header"].contains(&flag)
            && let Some((name, value)) = arg.split_once(':')
        {
            let value = self.header(name.trim(), None, value.trim());
            return format!("{name}: {value}");
        }
        if let Some((name, value)) = arg.split_once('=')
            && !name.contains("://")
        {
            let named = is_secret_name(name) && !is_harmless(value);
            let secret = named || looks_secret(value) || looks_random(value);
            if !secret || value.is_empty() || is_reference(value) {
                return arg;
            }
            let reference = self.move_out(&upper(name.trim_start_matches('-')), value);
            return format!("{name}={reference}");
        }
        if !arg.starts_with('-')
            && flag.starts_with('-')
            && !flag.contains('=')
            && is_secret_name(flag)
            && !is_harmless(&arg)
        {
            let name = upper(flag.trim_start_matches('-'));
            return self.move_out(&format!("{}_{name}", upper(self.server)), &arg);
        }
        if looks_secret(&arg) || looks_random(&arg) || has_scheme(&arg) {
            return self.move_out(&format!("{}_SECRET", upper(self.server)), &arg);
        }
        arg
    }

    /// Some services put the secret in the path, so a suspicious URL moves out as a whole.
    pub fn url(&mut self, repo: Option<&str>, url: &str) -> String {
        if self.rotated(repo, url) {
            return repo.unwrap_or_default().to_string();
        }
        let url = self.plain(url);
        if !is_reference(&url) && (looks_secret(&url) || looks_random(&url)) {
            return self.move_out(&format!("{}_URL", upper(self.server)), &url);
        }
        url
    }

    /// Protects the arguments. An argument that did not change since the last sync keeps the text
    /// that it has in the repo.
    pub fn args(&mut self, synced: &[String], repo: &[String], new: &[String]) -> Vec<String> {
        let mut kept: Vec<Option<&String>> = vec![None; new.len()];
        if synced.len() == repo.len() {
            for op in similar::capture_diff_slices(similar::Algorithm::Myers, synced, new) {
                match op {
                    similar::DiffOp::Equal {
                        old_index,
                        new_index,
                        len,
                    } => {
                        for offset in 0..len {
                            kept[new_index + offset] = Some(&repo[old_index + offset]);
                        }
                    }
                    similar::DiffOp::Replace {
                        old_index,
                        old_len,
                        new_index,
                        new_len,
                    } if old_len == new_len => {
                        for offset in 0..new_len {
                            let text = &repo[old_index + offset];
                            // Behind another option, the value has another meaning.
                            let same_place = offset == 0 || !text.starts_with("${");
                            if same_place && self.rotated(Some(text), &new[new_index + offset]) {
                                kept[new_index + offset] = Some(text);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        for (index, arg) in new.iter().enumerate() {
            let before = index.checked_sub(1).map(|index| new[index].as_str());
            out.push(match kept[index] {
                Some(repo) => repo.clone(),
                None => self.arg(before, arg),
            });
        }
        out
    }

    pub fn server(&mut self, server: &mut Server) {
        if let Some(command) = &mut server.command {
            *command = self.plain(command);
        }
        if let Some(url) = &mut server.url {
            *url = self.url(None, url);
        }
        server.args = self.args(&[], &[], &server.args);
        for (name, value) in &mut server.env {
            *value = self.env(name, None, value);
        }
        for (name, value) in &mut server.headers {
            *value = self.header(name, None, value);
        }
    }
}

/// Turns a name into one that `secrets.env` accepts.
fn upper(text: &str) -> String {
    let name: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("MCP_{name}")
    } else {
        name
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

    fn strings<const N: usize>(items: [&str; N]) -> Vec<String> {
        items.map(String::from).to_vec()
    }

    #[test]
    fn server_secrets_get_names() {
        let mut known = Secrets::default();
        known.insert("SHARED".into(), "shared-value-1".into());
        known.insert("SHORT_PASS".into(), "pa55wd".into());
        known.insert("API_KEY".into(), "other".into());
        let names = Names::default();
        let mut protector = Protector {
            server: "my-srv",
            known: &known,
            names: &names,
            reserved: &BTreeSet::from(["DB_PASS".to_string()]),
            used: BTreeSet::new(),
            hooks: "/home/me/hooks".into(),
            new: Vec::new(),
            problem: None,
            rotated: Vec::new(),
        };
        let map = |items: &[(&str, &str)]| -> BTreeMap<String, String> {
            items
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let mut server = Server {
            command: Some("/home/me/hooks/run".into()),
            args: strings([
                "--x=shared-value-1",
                "pa55wd",
                "-e",
                "GH_TOKEN=abc",
                "--api-key",
                "k3y",
                "--mode",
                "fast",
                "-H",
                "Cookie: a=b",
            ]),
            env: map(&[
                ("API_KEY", "abc"),
                ("MODE", "fast"),
                ("T", "${ALREADY}"),
                ("DB_PASS", "x"),
            ]),
            url: Some("https://x.example/s/Zk3kq9Xw2LmN8vRt5YpB1c/mcp".into()),
            headers: map(&[
                ("Authorization", "Bearer tok"),
                ("X-Team", "k 1"),
                ("Accept", "text/plain"),
            ]),
            ..Server::default()
        };
        protector.server(&mut server);
        assert_eq!(server.command.unwrap(), "${AGENTCFG_HOOKS}/run");
        assert_eq!(
            server.args,
            strings([
                "--x=${SHARED}",
                "${SHORT_PASS}",
                "-e",
                "GH_TOKEN=${GH_TOKEN}",
                "--api-key",
                "${MY_SRV_API_KEY}",
                "--mode",
                "fast",
                "-H",
                "Cookie: ${MY_SRV_COOKIE}",
            ])
        );
        assert_eq!(server.url.unwrap(), "${MY_SRV_URL}");
        let env = map(&[
            ("API_KEY", "${MY_SRV_API_KEY_2}"),
            ("MODE", "fast"),
            ("T", "${ALREADY}"),
            ("DB_PASS", "${MY_SRV_DB_PASS}"),
        ]);
        assert_eq!(server.env.len(), env.len());
        assert_eq!(server.env["MODE"], "fast");
        assert_eq!(server.env["T"], "${ALREADY}");
        assert_eq!(
            server.env["DB_PASS"], "${MY_SRV_DB_PASS}",
            "the repo uses DB_PASS"
        );
        assert!(
            server.env["API_KEY"].starts_with("${MY_SRV_"),
            "{}",
            server.env["API_KEY"]
        );
        assert_ne!(
            server.env["API_KEY"], "${MY_SRV_API_KEY}",
            "it has another value than --api-key"
        );
        assert_eq!(server.headers["Authorization"], "Bearer ${MY_SRV_TOKEN}");
        assert_eq!(server.headers["X-Team"], "${MY_SRV_X_TEAM}");
        assert_eq!(server.headers["Accept"], "text/plain");
        assert_eq!(protector.problem, None);
    }

    #[test]
    fn unchanged_arguments_keep_their_text() {
        let (known, names) = (Secrets::default(), Names::default());
        let mut protector = Protector {
            server: "s",
            known: &known,
            names: &names,
            reserved: &BTreeSet::from(["DB_PASS".to_string()]),
            used: BTreeSet::new(),
            hooks: "/hooks".into(),
            new: Vec::new(),
            problem: None,
            rotated: Vec::new(),
        };
        let args = protector.args(
            &strings(["--token", "x", "--mode", "fast"]),
            &strings(["--token", "${TOK}", "--mode", "${MODE:-fast}"]),
            &strings(["--token", "x", "--verbose", "--mode", "fast"]),
        );
        assert_eq!(
            args,
            strings(["--token", "${TOK}", "--verbose", "--mode", "${MODE:-fast}"])
        );
        let args = protector.args(
            &strings(["--token", "x", "--mode", "fast"]),
            &strings(["--token", "${TOK}", "--mode", "${MODE:-fast}"]),
            &strings(["--token", "y", "--mode", "slow"]),
        );
        assert_eq!(args, strings(["--token", "${TOK}", "--mode", "slow"]));
        assert_eq!(protector.rotated, ["TOK"]);
        let args = protector.args(
            &strings(["--token", "x"]),
            &strings(["--token", "${TOK}"]),
            &strings(["--config", "/etc/srv.toml"]),
        );
        assert_eq!(args, strings(["--config", "/etc/srv.toml"]));
        assert_eq!(
            protector.header("Authorization", Some("Bearer ${A}"), "Bearer new"),
            "Bearer ${A}"
        );
        assert!(protector.new.is_empty());
    }

    #[test]
    fn a_server_that_cannot_be_read_in_full_is_refused() {
        let read = |value| Server::read(Harness::Codex, &value);
        assert!(read(json!({"command": "a", "args": ["x"]})).is_ok());
        for value in [
            json!({"command": "a", "args": ["--port", 8080]}),
            json!({"command": "a", "env": {"A": 1}}),
            json!({"command": ["a"]}),
            json!({"command": "a", "url": "b"}),
            json!({}),
        ] {
            assert!(read(value.clone()).is_err(), "{value}");
        }
    }
}
