//! Recognizes secrets, so that `agentcfg upload` can keep them out of the config repo.
//!
//! No list of token formats is complete, so names matter most: a value counts as secret when its
//! name says so, whatever it looks like.

use crate::preview::clean;
use crate::secrets::Secrets;
use anyhow::{Result, bail};
use std::collections::BTreeSet;

/// The last check before anything is shown or sent. It looks only at new lines, because the repo
/// may already contain something that looks like a secret.
pub fn check_for_secrets(
    file: &str,
    old: Option<&[u8]>,
    new: &[u8],
    secrets: &Secrets,
) -> Result<()> {
    let old = String::from_utf8_lossy(old.unwrap_or_default());
    let new = String::from_utf8_lossy(new);
    // Prose has examples such as `token: abc`. A data file has real values.
    let data = [
        ".json", ".jsonc", ".toml", ".yaml", ".yml", ".ini", ".env", ".conf",
    ];
    let strict = data.iter().any(|end| file.ends_with(end));
    let known: BTreeSet<&str> = old.lines().collect();
    for line in new.lines().filter(|line| !known.contains(line)) {
        let named = named_values(line)
            .iter()
            .any(|(name, value)| is_secret_name(name) && is_literal(value, strict));
        if secrets.found_in(line).is_some() || looks_secret(line) || named {
            bail!(
                "Couldn't upload {}, because a new line looks like it has a password or token. Remove it and try again.",
                clean(file)
            );
        }
    }
    Ok(())
}

/// Whether a value is written out, and not a reference such as `${NAME}` or a placeholder.
fn is_literal(value: &str, strict: bool) -> bool {
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    let placeholder = [
        "your",
        "example",
        "xxx",
        "...",
        "changeme",
        "placeholder",
        "***",
    ]
    .iter()
    .any(|word| lower.contains(word))
        || value.starts_with(['<', '{', '[', '$', '(', '%'])
        || [
            "true", "false", "null", "none", "string", "password", "secret", "token", "key",
            "required", "optional",
        ]
        .contains(&&*lower);
    if placeholder {
        // A password may start with one of these characters, so only a whole reference is safe.
        return strict && value.starts_with('$') && !is_reference(value) && value.len() >= 4;
    }
    let letters = value.chars().any(char::is_alphabetic);
    let digits = value.chars().any(|c| c.is_ascii_digit());
    if strict {
        value.len() >= 4
    } else {
        value.len() >= 8 && letters && digits
    }
}

/// Whether the text only consists of references and an optional scheme, such as "Bearer ${NAME}".
pub fn is_reference(text: &str) -> bool {
    let mut rest = text.trim();
    if let Some((scheme, value)) = rest.split_once(' ')
        && scheme.chars().all(char::is_alphabetic)
    {
        rest = value.trim();
    }
    if rest.starts_with("{env:") {
        return rest.ends_with('}');
    }
    // A shell variable without braces. A password can also start with a dollar sign, but it rarely
    // looks like NAME.
    if let Some(name) = rest.strip_prefix('$')
        && crate::secrets::is_name(name)
        && !name.chars().any(|c| c.is_ascii_lowercase())
    {
        return true;
    }
    let mut found = false;
    while let Some(body) = rest.strip_prefix("${") {
        let Some(end) = body.find('}') else {
            return false;
        };
        rest = &body[end + 1..];
        found = true;
    }
    found && rest.is_empty()
}

/// Finds pairs such as `name: value`, `"name": "value"`, `NAME=value` and `--name value`.
fn named_values(line: &str) -> Vec<(String, String)> {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let value = |text: &str| {
        let text = text.trim_start_matches([' ', '"', '\'', '`', '\\']);
        let mut words = text.split([' ', '"', '\'', '`', ',', ';', '\\']);
        let first = words.next().unwrap_or_default();
        let scheme = ["bearer", "basic", "token"].contains(&&*first.to_ascii_lowercase());
        let word = if scheme {
            words.next().unwrap_or_default()
        } else {
            first
        };
        word.to_string()
    };
    let mut out = Vec::new();
    for (at, _) in line.match_indices([':', '=']) {
        let before = line[..at].trim_end_matches([' ', '"', '\'', '`', '\\']);
        let start = before.rfind(|c| !part(c)).map_or(0, |i| {
            i + before[i..].chars().next().map_or(1, char::len_utf8)
        });
        out.push((before[start..].to_string(), value(&line[at + 1..])));
    }
    for (at, _) in line.match_indices("--") {
        let flag: String = line[at + 2..].chars().take_while(|c| part(*c)).collect();
        let rest = &line[at + 2 + flag.len()..];
        if rest.starts_with([' ', '"', '\'']) {
            let rest = rest.trim_start_matches(['"', '\'', ',', ' ']);
            out.push((flag, value(rest)));
        }
    }
    out
}

/// Recognizes the tokens of common services, private keys, and secrets inside URLs.
pub fn looks_secret(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_live_",
        "sk_test_",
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
        "GOCSPX-",
        "sntrys_",
    ];
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY") {
        return true;
    }
    if text.contains("hooks.slack.com/services/") || text.contains("/api/webhooks/") {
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
        .filter_map(|word| word.split_once("://"))
        .any(|(_, rest)| {
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            // A password may contain an @ or a slash, so this looks at everything before the last @.
            let host = if host.contains('@') { host } else { rest };
            let login = host
                .rsplit_once('@')
                .and_then(|(login, _)| login.split_once(':'));
            let query = rest
                .split_once('?')
                .map(|(_, query)| query)
                .unwrap_or_default();
            login.is_some_and(|(_, password)| {
                !password.is_empty()
                    && !is_reference(password)
                    && !["password", "pass"].contains(&password)
            }) || query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .any(|(name, value)| is_secret_name(name) && is_literal(value, true))
        })
}

/// Whether the text contains a long random string or a UUID. Prose also has these, for example as
/// commit ids, so this only applies to MCP servers and settings.
pub fn looks_random(text: &str) -> bool {
    let hashes = ["sha256:", "sha512-", "sha256-"]
        .iter()
        .any(|hash| text.contains(hash));
    let long = |word: &str| {
        let digits = word.bytes().filter(u8::is_ascii_digit).count();
        word.len() >= 20 && digits >= 3 && word.bytes().any(|b| b.is_ascii_alphabetic())
    };
    let uuid = |word: &str| {
        let lengths: Vec<usize> = word.split('-').map(str::len).collect();
        lengths == [8, 4, 4, 4, 12] && word.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
    };
    !hashes
        && (text.split(|c: char| !c.is_ascii_alphanumeric()).any(long)
            || text
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(uuid))
}

/// Whether a setting, header, flag or variable with this name usually holds a secret.
pub fn is_secret_name(name: &str) -> bool {
    let mut words: Vec<String> = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() || (c.is_ascii_uppercase() && lower) {
            words.push(String::new());
        }
        lower = c.is_ascii_lowercase();
        if c.is_ascii_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.push(c.to_ascii_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    let last = words.last().map(String::as_str).unwrap_or_default();
    // These hold a number, a file, or the name of something that holds the secret.
    if [
        "helper", "file", "path", "name", "limit", "type", "count", "budget", "var", "vars", "env",
        "ttl", "command", "id",
    ]
    .contains(&last)
    {
        return false;
    }
    let secret = [
        "token",
        "secret",
        "secrets",
        "password",
        "passwd",
        "pass",
        "pwd",
        "passphrase",
        "credential",
        "credentials",
        "creds",
        "apikey",
        "authorization",
        "cookie",
        "webhook",
        "dsn",
        "pat",
        "bearer",
        "jwt",
    ];
    ["key", "keys"].contains(&last) || words.iter().any(|word| secret.contains(&word.as_str()))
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
            "postgres://app:S3cr$tPassw0rd@db.example/x",
            "postgres://app:p@ss/word1@db.example/x",
            "https://x.example/mcp?api_key=abcdef123",
            "https://hooks.slack.com/services/T0/B0/x",
        ] {
            assert!(looks_secret(text), "{text}");
        }
        for text in [
            "ask-questions-about-the-task-list-2024",
            "sk-learn is a library",
            "https://example.com/mcp?mode=fast&token=${T}",
            "https://me:${PASS}@example.com/x",
            "ssh://git@github.com:22/x",
            "npm_config_registry",
            "8f14e45fceea167a5a36dedd4bea2543",
        ] {
            assert!(!looks_secret(text), "{text}");
        }
        assert!(looks_random(
            "https://x.example/s/Zk3kq9Xw2LmN8vRt5YpB1c/mcp"
        ));
        assert!(looks_random("7f3c9a1e-1b2c-4d5e-8f90-0123456789ab"));
        assert!(!looks_random(
            "@modelcontextprotocol/server-everything@2025.11.25"
        ));
        assert!(!looks_random("img@sha256:0123456789abcdef0123456789abcdef"));
    }

    #[test]
    fn recognizes_secret_names() {
        for name in [
            "GITHUB_TOKEN",
            "apiKey",
            "X-Api-Key",
            "Authorization",
            "db_password",
            "DB_PASS",
            "key",
            "clientSecret",
            "AWS_SECRET_ACCESS_KEY",
            "SLACK_WEBHOOK_URL",
            "SENTRY_DSN",
            "Cookie",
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
            "bearer_token_env_var",
            "auth",
            "compass",
            "KEYBOARD",
            "token_file",
        ] {
            assert!(!is_secret_name(name), "{name}");
        }
    }

    #[test]
    fn checks_new_lines_of_files() {
        let secret = |file: &str, line: &str| {
            check_for_secrets(file, None, line.as_bytes(), &Secrets::default()).is_err()
        };
        for line in [
            r#"{"api_key": "0a1b2c", "x": 1}"#,
            r#""password": "hunter2""#,
            "db_pass = 'abcd'",
            r#""args": ["--api-key", "7f3c9a"]"#,
            r#""command": "curl -H 'Authorization: Bearer 0123456789abcdef' x""#,
            r#""token": "$ecret9""#,
        ] {
            assert!(secret("a.json", line), "{line}");
        }
        assert!(secret("SKILL.md", "Use `API_KEY=0a1b2c3d4e` here."));
        for (file, line) in [
            ("a.json", r#""Authorization": "Bearer ${X}""#),
            ("a.json", r#""token": "{env:X}", "maxTokens": "1000""#),
            ("a.toml", "bearer_token_env_var = \"GITHUB\""),
            ("SKILL.md", "Set `API_KEY=your-key-1234` and token: string."),
            (
                "SKILL.md",
                "curl -H \"Authorization: Bearer $GITHUB_TOKEN\" https://x",
            ),
            (
                "SKILL.md",
                "The key: value pairs. The password: choose one.",
            ),
            ("SKILL.md", "See commit 8f14e45fceea167a5a36dedd4bea2543."),
        ] {
            assert!(!secret(file, line), "{file}: {line}");
        }
    }

    #[test]
    fn references() {
        for text in ["${A}", "Bearer ${A}", "$A", "{env:A}", "${A}${B:-c}"] {
            assert!(is_reference(text), "{text}");
        }
        for text in ["", "a", "x${A}", "${A}x", "$a$b", "S3cr$t", "Bearer x"] {
            assert!(!is_reference(text), "{text}");
        }
    }
}
