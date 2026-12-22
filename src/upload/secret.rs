//! Recognizes secrets, so that `agentcfg upload` can keep them out of the config repo.
//!
//! No list of token formats is complete, so names matter most: a value counts as secret when its
//! name says so, whatever it looks like. How strict the check is depends on the place. In an MCP
//! server a wrong guess only moves a value to `secrets.env`. In a skill it blocks the upload, and
//! source code is full of words such as `key` and `token`.

use crate::preview::clean;
use crate::secrets::Secrets;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// Instructions and documentation, which have examples.
    Prose,
    /// JSON, TOML and similar files, which have real values.
    Data,
    /// Scripts and source code.
    Code,
}

/// Looks for secrets in the new lines of a file. The repo may already contain something that looks
/// like a secret. Returns a description of the first one, without its value.
pub fn secret_in_file(
    file: &str,
    old: Option<&[u8]>,
    new: &[u8],
    secrets: &Secrets,
) -> Option<String> {
    let old = String::from_utf8_lossy(old.unwrap_or_default());
    let new = String::from_utf8_lossy(new);
    let end = Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let place = match end {
        "md" | "mdx" | "txt" | "rst" | "" if !new.starts_with("#!") => Place::Prose,
        "json" | "jsonc" | "json5" | "toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" | "env"
        | "properties" => Place::Data,
        _ => Place::Code,
    };
    // In a style sheet, `--token-color` is the name of a color.
    let style = ["css", "scss", "less"].contains(&end);
    let known: BTreeSet<&str> = old.lines().collect();
    let mut lines = new
        .lines()
        .enumerate()
        .filter(|(_, line)| !known.contains(line));
    let found = lines.find(|(_, line)| {
        secrets.found_in(line) || looks_secret(line) || (!style && has_named_secret(line, place))
    });
    if let Some((number, _)) = found {
        return Some(format!("{} line {}", clean(file), number + 1));
    }
    // A file such as token.txt may hold nothing but the token.
    let text = new.trim();
    let only_token = text.len() >= 20 && !text.contains(char::is_whitespace) && looks_random(text);
    (only_token && old.trim() != text).then(|| clean(file))
}

/// Whether a list or a text of a setting contains a secret, such as `--token abc` in a command.
pub fn secret_in_setting(text: &str, secrets: &Secrets) -> bool {
    // Random parts are common in settings, for example in the names of tools. In a URL they often
    // are the secret itself.
    let mut parts = text.split([' ', '"', '\'', ',', '(', ')']);
    let url = parts.any(|part| part.contains("://") && looks_random(part));
    url || secrets.found_in(text)
        || looks_secret(text)
        || has_scheme(text)
        || has_named_secret(text, Place::Data)
}

/// Whether the text is the value of an authorization header, whatever its name is.
pub fn has_scheme(text: &str) -> bool {
    let Some((scheme, value)) = text.trim().split_once(' ') else {
        return false;
    };
    let value = value.trim();
    ["bearer", "basic"].contains(&&*scheme.to_ascii_lowercase())
        && !value.contains(' ')
        && value.len() >= 4
        && !is_reference(value)
}

struct Named {
    name: String,
    value: String,
    quoted: bool,
    /// Written as `NAME=value` without spaces, as in a shell.
    tight: bool,
    flag: bool,
}

fn has_named_secret(line: &str, place: Place) -> bool {
    named_values(line).iter().any(|named| {
        let Named { name, value, .. } = named;
        let shell = named.tight && !name.chars().any(|c| c.is_ascii_lowercase());
        let secret_name = if named.flag || shell {
            is_secret_name(name)
        } else {
            is_secret_setting(name)
        };
        if !secret_name || !is_literal(value) {
            return false;
        }
        let digits = value.chars().any(|c| c.is_ascii_digit());
        let mixed = value.len() >= 8 && digits && value.chars().any(char::is_alphabetic);
        // A variable, a call or an element of a list, such as `$token`, `load()` or `config.token`.
        let expression = value.starts_with('$')
            || value.contains(['(', ')', '[', ']', '{'])
            || (value.contains('.') && !digits);
        match place {
            Place::Prose => mixed && !expression,
            Place::Data if named.quoted => {
                let template = (value.starts_with('<') && value.ends_with('>'))
                    || value.starts_with("{{")
                    || (value.starts_with('%') && value.ends_with('%'));
                !template
            }
            Place::Data => !value.starts_with(['<', '{', '[', '(', '%']),
            Place::Code if named.quoted => {
                // The name of a field, as in `TOKEN_KEY = "auth_token"`.
                let field = !digits && is_secret_setting(value);
                !value.starts_with(['$', '<', '{', '%']) && !field
            }
            // Without quotes this is a variable or a call, except in a shell script.
            Place::Code => (shell || named.flag) && !expression,
        }
    })
}

/// Whether a value is written out, and not a reference, a placeholder or a plain option.
fn is_literal(value: &str) -> bool {
    let value = value.trim();
    if value.len() < 4 || is_reference(value) || is_harmless(value) || is_variable(value) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    let placeholder = [
        "your",
        "example",
        "xxx",
        "...",
        "placeholder",
        "***",
        "changeme",
        "change-me",
    ];
    !placeholder.iter().any(|word| lower.contains(word))
}

/// Whether the value is itself the name of a variable, such as `EXA_API_KEY`. Some settings hold the
/// name of the variable that has the secret.
pub fn is_variable(value: &str) -> bool {
    crate::secrets::is_name(value)
        && value.contains('_')
        && !value.chars().any(|c| c.is_ascii_lowercase())
}

/// Words and numbers that are never a secret, even when the name says so.
pub fn is_harmless(value: &str) -> bool {
    const WORDS: &[&str] = &[
        "true",
        "false",
        "null",
        "none",
        "undefined",
        "string",
        "number",
        "boolean",
        "text",
        "password",
        "secret",
        "token",
        "key",
        "required",
        "optional",
        "basic",
        "bearer",
        "oauth",
        "oauth2",
        "auto",
        "on",
        "off",
        "yes",
        "no",
        "enabled",
        "disabled",
        "all",
        "any",
        "not-needed",
        "not_needed",
        "dummy",
        "local",
        "keyring",
        "keychain",
        "file",
        "env",
        "test",
        "enter",
        "inherit",
        "header",
        "query",
        "cookie",
    ];
    // A version such as `^0.6.0`. Digits alone could be a PIN or a password.
    let version = |c: char| c.is_ascii_digit() || "^~<>=.*x- ".contains(c);
    WORDS.contains(&&*value.to_ascii_lowercase())
        || (value.len() < 12 && value.contains('.') && value.chars().all(version))
}

/// Whether the text only consists of references and an optional scheme, such as "Bearer ${NAME}".
/// A default, as in `${NAME:-abc}`, is written out and could be the secret.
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
        if let Some((_, default)) = body[..end].split_once(":-")
            && !default.is_empty()
            && !is_harmless(default)
        {
            return false;
        }
        rest = &body[end + 1..];
        found = true;
    }
    found && rest.is_empty()
}

/// Finds pairs such as `name: value`, `"name": "value"`, `NAME=value` and `--name value`.
fn named_values(line: &str) -> Vec<Named> {
    const QUOTES: [char; 3] = ['"', '\'', '`'];
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    // Returns the value and whether it is quoted. Quotes inside JSON text have a backslash.
    let value = |text: &str| -> (String, bool) {
        let text = text.trim_start_matches([' ', '\\']);
        let quote = text.chars().next().filter(|c| QUOTES.contains(c));
        let whole = match quote {
            Some(quote) => text[1..].split([quote, '\\']).next(),
            None => text
                .split(|c: char| QUOTES.contains(&c) || " ,;\\".contains(c))
                .next(),
        };
        let whole = whole.unwrap_or_default().trim();
        let mut words = whole.split(' ');
        let first = words.next().unwrap_or_default().to_ascii_lowercase();
        if quote.is_some() && ["bearer", "basic", "token"].contains(&&*first) {
            return (words.next().unwrap_or_default().to_string(), true);
        }
        if quote.is_none() && ["bearer", "basic"].contains(&&*first) {
            let rest = text[whole.len()..].trim_start();
            let stop = |c: char| QUOTES.contains(&c) || " ,;\\".contains(c);
            return (
                rest.split(stop).next().unwrap_or_default().to_string(),
                true,
            );
        }
        // Several words are a sentence, such as the label of a password field.
        let sentence = whole.contains(' ');
        (
            if sentence {
                String::new()
            } else {
                whole.to_string()
            },
            quote.is_some(),
        )
    };
    // Returns the name at the end of a text, and what is in front of it.
    let name_at_end = |text: &str| -> (String, usize) {
        // Also skips the end of `config["name"]`.
        let text = text.trim_end_matches([' ', '\\', '"', '\'', '`', ']', '?', '!']);
        let start = text
            .char_indices()
            .rev()
            .take_while(|(_, c)| part(*c))
            .last();
        let start = start.map_or(text.len(), |(i, _)| i);
        (text[start..].to_string(), start)
    };
    let mut out = Vec::new();
    for (at, separator) in line.match_indices([':', '=']) {
        let (before, after) = (&line[..at], &line[at + 1..]);
        // Not an assignment: `==`, `=>`, `::` and `://`.
        if after.starts_with(['=', '>', ':', '/']) || before.ends_with(['=', ':', '!', '<', '>']) {
            continue;
        }
        let (mut name, start) = name_at_end(before);
        // A type may stand between the name and the value, as in `apiKey: string = "abc"`.
        if separator == "="
            && let Some(typed) = before[..start]
                .trim_end_matches([' ', '&'])
                .strip_suffix(':')
        {
            name = name_at_end(typed).0;
        }
        let flag = name.starts_with("--");
        let tight = before.ends_with(part) && !after.starts_with(' ');
        let (value, quoted) = value(after);
        out.push(Named {
            name,
            value,
            quoted,
            tight,
            flag,
        });
    }
    for (at, _) in line.match_indices("--") {
        let name: String = line[at + 2..].chars().take_while(|c| part(*c)).collect();
        let rest = &line[at + 2 + name.len()..];
        if !name.is_empty() && rest.starts_with([' ', '"', '\'', '\\']) {
            let rest = rest.trim_start_matches(['"', '\'', ',', ' ', '\\']);
            // In `add_argument("--token", help="...")`, an option of the call follows.
            let option = rest.trim_start_matches(part).starts_with('=');
            if !rest.starts_with('-') && !option {
                let (value, quoted) = value(rest);
                out.push(Named {
                    name,
                    value,
                    quoted,
                    tight: false,
                    flag: true,
                });
            }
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
        .any(url_has_secret)
}

fn url_has_secret(word: &str) -> bool {
    let Some((scheme, rest)) = word.split_once("://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // In the address of a database, people often leave a slash in the password as it is.
    let web = scheme.ends_with("http") || scheme.ends_with("https");
    let host = if web || host.contains('@') {
        host
    } else {
        rest
    };
    let login = host
        .rsplit_once('@')
        .and_then(|(login, _)| login.split_once(':'));
    let password = login.is_some_and(|(user, password)| {
        password != user
            && !password.is_empty()
            && !is_reference(password)
            && !is_harmless(password)
            && !["pass", "user:password"].contains(&password)
    });
    let query = rest
        .split_once('?')
        .map(|(_, query)| query)
        .unwrap_or_default();
    let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    password || pairs.any(|(name, value)| is_secret_name(name) && is_literal(value))
}

/// Whether the text contains a long random string or a UUID. Prose and code also have these, for
/// example as commit ids, so this only applies to MCP servers and to URLs in settings.
pub fn looks_random(text: &str) -> bool {
    let long = |word: &str| {
        let digits = word.bytes().filter(u8::is_ascii_digit).count();
        word.len() >= 20 && digits >= 3 && word.bytes().any(|b| b.is_ascii_alphabetic())
    };
    let uuid = |word: &str| {
        let lengths: Vec<usize> = word.split('-').map(str::len).collect();
        lengths == [8, 4, 4, 4, 12] && word.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
    };
    // Checksums, pinned commits and store paths are public.
    if ["sha256:", "sha512-", "sha256-", "/nix/store/"]
        .iter()
        .any(|public| text.contains(public))
    {
        return false;
    }
    let commit = |word: &str| {
        let at = word.as_ptr() as usize - text.as_ptr() as usize;
        word.len() == 40
            && word.chars().all(|c| c.is_ascii_hexdigit())
            && text[..at].ends_with(['@', '#'])
    };
    let mut words = text.split(|c: char| !c.is_ascii_alphanumeric());
    words.any(|word| long(word) && !commit(word))
        || text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(uuid)
}

/// Splits a name such as `DB_PASS`, `x-api-key` or `apiKey` into lower-case words.
fn words(name: &str) -> Vec<String> {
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
    // `API_KEY_PROD` and `DB_PASSWORD2` are still a key and a password.
    for word in &mut words {
        let end = word.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        word.truncate(end);
    }
    words.retain(|word| !word.is_empty());
    let variant = [
        "prod",
        "production",
        "dev",
        "development",
        "live",
        "staging",
        "stage",
        "test",
        "main",
        "default",
        "new",
        "old",
        "backup",
        "primary",
        "secondary",
    ];
    while words.len() > 1
        && words
            .last()
            .is_some_and(|word| variant.contains(&word.as_str()))
    {
        words.pop();
    }
    words
}

/// Whether a header, flag or variable with this name usually holds a secret.
pub fn is_secret_name(name: &str) -> bool {
    let words = words(name);
    let last = words.last().map(String::as_str).unwrap_or_default();
    is_secret_setting(name) || (["key", "keys", "auth"].contains(&last) && !holds_a_name(&words))
}

/// Whether the value is a number, a file, or the name of something that holds the secret.
fn holds_a_name(words: &[String]) -> bool {
    const LAST: &[&str] = &[
        "helper", "file", "path", "name", "limit", "type", "count", "budget", "var", "vars", "env",
        "ttl", "command", "id", "store", "url", "endpoint", "field", "prefix", "size", "length",
        "index",
    ];
    let last = words.last().map(String::as_str).unwrap_or_default();
    let env_key = words.len() >= 2 && words[words.len() - 2] == "env" && last == "key";
    let webhook = words.iter().any(|word| word == "webhook" || word == "dsn");
    // Vault calls one half of a login the secret id.
    let secret_id = words.ends_with(&["secret".to_string(), "id".to_string()]);
    env_key || (LAST.contains(&last) && !webhook && !secret_id)
}

/// Like `is_secret_name`, for settings and code. There, a plain `key` is any kind of key.
pub fn is_secret_setting(name: &str) -> bool {
    const ENDINGS: &[&str] = &[
        "password",
        "passwd",
        "passphrase",
        "token",
        "secret",
        "apikey",
        "accesskey",
        "secretkey",
        "privatekey",
        "authkey",
    ];
    const ANYWHERE: &[&str] = &[
        "secrets",
        "credential",
        "credentials",
        "creds",
        "authorization",
        "webhook",
        "dsn",
        "bearer",
        "jwt",
    ];
    const BEFORE_KEY: &[&str] = &[
        "api",
        "access",
        "secret",
        "private",
        "auth",
        "encryption",
        "signing",
        "account",
        "master",
        "service",
        "license",
        "subscription",
        "app",
        "deploy",
        "ssh",
        "session",
        "integration",
    ];
    let words = words(name);
    if holds_a_name(&words) {
        return false;
    }
    let last = words.last().map(String::as_str).unwrap_or_default();
    let before = words
        .len()
        .checked_sub(2)
        .map(|at| words[at].as_str())
        .unwrap_or_default();
    words.iter().any(|word| {
        ANYWHERE.contains(&word.as_str()) || ENDINGS.iter().any(|end| word.ends_with(end))
    }) || ["pass", "pwd", "pw", "pat", "cookie"].contains(&last)
        || (["key", "keys"].contains(&last) && BEFORE_KEY.contains(&before))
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
            "http://localhost:5173/@vite/client",
            "postgres://postgres:postgres@localhost:5432/app",
            "postgres://user:password@host/db",
        ] {
            assert!(!looks_secret(text), "{text}");
        }
        assert!(looks_random(
            "https://x.example/s/Zk3kq9Xw2LmN8vRt5YpB1c/mcp"
        ));
        assert!(looks_random("7f3c9a1e-1b2c-4d5e-8f90-0123456789ab"));
        for text in [
            "@modelcontextprotocol/server-everything@2025.11.25",
            "img@sha256:0123456789abcdef0123456789abcdef",
            "git+https://github.com/o/r@8f14e45fceea167a5a36dedd4bea25438f14e45f",
            "/nix/store/0c5m1x2y3z4a5b6c7d8f9g0h1i2j3k4l-srv/index.js",
        ] {
            assert!(!looks_random(text), "{text}");
        }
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
            "PGPASSWORD",
            "apitoken",
            "accesskey",
            "BASIC_AUTH",
            "MYSQL_PWD",
            "VAULT_SECRET_ID",
            "API_KEY_PROD",
            "DB_PASSWORD2",
            "DB_PASS_PROD",
            "GH_PAT",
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
            "compass",
            "KEYBOARD",
            "token_file",
            "env_key",
            "pass-through",
            "TEAM_ID",
            "cli_auth_credentials_store",
            "TOKEN_URL",
        ] {
            assert!(!is_secret_name(name), "{name}");
        }
        for name in ["key", "cache-key", "primary_key", "auth", "sortKey"] {
            assert!(!is_secret_setting(name), "{name}");
        }
        assert!(is_secret_setting("api_key") && is_secret_setting("privateKey"));
    }

    fn secret(file: &str, line: &str) -> bool {
        secret_in_file(file, None, line.as_bytes(), &Secrets::default()).is_some()
    }

    #[test]
    fn finds_secrets_in_files() {
        for (file, line) in [
            ("a.json", r#"{"api_key": "0a1b2c", "x": 1}"#),
            ("a.json", r#""password": "hunter2""#),
            ("a.ini", "db_pass = 'abcd'"),
            ("a.yaml", "password: hunter2"),
            ("a.yaml", "password: 12345678"),
            ("a.json", r#""args": ["--api-key", "7f3c9a"]"#),
            (
                "a.json",
                r#""command": "curl -H 'Authorization: Bearer 0123456789abcdef' x""#,
            ),
            ("a.json", r#""token": "$ecret9""#),
            ("a.json", r#""API_KEY": "${API_KEY:-summer-rain}""#),
            ("SKILL.md", "Use `API_KEY=0a1b2c3d4e` here."),
            ("deploy.sh", "export DB_PASSWORD=hunter2"),
            ("deploy.sh", "API_KEY='summer-rain-falls'"),
            ("deploy", "#!/bin/sh\nrun --token hunter2"),
            ("run.py", "password = \"correct-horse-battery\""),
            ("run.py", "os.environ[\"EXA_API_KEY\"] = \"7f3c9a1e-1b2c\""),
            ("run.ts", "const apiKey: string = \"7f3c9a1e-1b2c\";"),
            ("run.py", "API_KEY: str = \"summer-rain-1\""),
            ("run.sh", "export ZAI_API_KEY=8f14e45fceea.Xk29abQ7"),
            ("SKILL.md", "export ZAI_API_KEY=8f14e45fceea.Xk29abQ7"),
            ("a.json", r#""password": "it's-S3cret-99""#),
            ("a.json", r#""password": "%tRw92kLmQ""#),
            ("a.json", r#""api_key_prod": "summer-rain-1""#),
            ("token.txt", "0a1b2c3d4e5f6a7b8c9d0a1b2c3d4e5f6a7b8c9d\n"),
        ] {
            assert!(secret(file, line), "{file}: {line}");
        }
        let text = b"a\nb\ntoken = \"hunter2\"\n";
        let found = secret_in_file("x/run.py", None, text, &Secrets::default());
        assert_eq!(found.as_deref(), Some("x/run.py line 3"));
    }

    #[test]
    fn leaves_ordinary_files_alone() {
        for (file, line) in [
            ("a.json", r#""Authorization": "Bearer ${X}""#),
            ("a.json", r#""token": "{env:X}", "maxTokens": "1000""#),
            ("a.toml", "bearer_token_env_var = \"GITHUB\""),
            ("a.toml", "env_key = \"OPENROUTER_API_KEY\""),
            ("a.toml", "cli_auth_credentials_store = \"keyring\""),
            ("package.json", r#""cookie": "^0.6.0""#),
            ("a.json", r#"{"key": "Enter"}"#),
            ("a.json", r#"{"password": "Enter the password"}"#),
            ("a.yaml", "key: build-cache"),
            ("run.py", "rows = sorted(rows, key=itemgetter(1))"),
            ("run.py", "token = tokens[index1]"),
            ("run.py", "if token == \"abcdef\":"),
            ("run.js", "const key = hash256(data);"),
            (
                "run.ts",
                "function f(token: string, password: Password1) {}",
            ),
            ("run.sh", "API_KEY=$(pass show api1)"),
            (
                "run.sh",
                "curl -H \"Authorization: Bearer $GITHUB_TOKEN\" https://x",
            ),
            (
                "run.py",
                "parser.add_argument(\"--token\", help=\"API token\")",
            ),
            ("run.py", "parser.add_argument(\"--api-key\", default=None)"),
            ("run.py", "p.add_argument(\"--password\", required=True)"),
            ("run.py", "args = [\"--token\", token]"),
            ("run.sh", "curl-it --token \"$token\""),
            ("run.sh", "API_KEY=\"$api_key\""),
            ("run.sh", "TOKEN=\"$(get_token)\""),
            ("run.js", "const TOKEN_KEY = \"auth_token\";"),
            ("a.css", "--shiki-token-keyword: #d73a49;"),
            ("a.yml", "secrets: inherit"),
            ("a.yml", "token: ${{ secrets.GITHUB_TOKEN }}"),
            (
                "a.json",
                r#""password": "<password>", "token": "{{token}}""#,
            ),
            ("SKILL.md", "Set `API_KEY=your-key-1234` and token: string."),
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
    fn checks_settings_as_a_whole_but_urls_alone() {
        let secret = |text: &str| secret_in_setting(text, &Secrets::default());
        for text in [
            r#"["push","--token","hunter2"]"#,
            "Bearer mcp_Xk29-abQ7-fLw81-Zp",
            "curl https://x.example/s/Zk3kq9Xw2LmN8vRt5YpB1c",
        ] {
            assert!(secret(text), "{text}");
        }
        for text in [
            r#"["Bash(curl http://localhost:3000/*)","mcp__7f3c9a1e-1b2c-4d5e-8f90-0123456789ab__search"]"#,
            "Bearer ${TOKEN}",
            "basic",
        ] {
            assert!(!secret(text), "{text}");
        }
    }

    #[test]
    fn odd_text_does_not_crash() {
        let parts = [
            "é", "\"", "'", "\\", "=", ":", "--", "token", "日本", "]", "$", "{", " ", "Bearer",
            "@", "://", "\u{202e}",
        ];
        let mut seed: usize = 7;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..8 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345) % 2_147_483_648;
                text += parts[(seed >> 8) % parts.len()];
            }
            for file in ["a.md", "a.json", "a.py"] {
                secret_in_file(file, None, text.as_bytes(), &Secrets::default());
            }
            secret_in_setting(&text, &Secrets::default());
            is_secret_name(&text);
        }
    }

    #[test]
    fn references() {
        for text in [
            "${A}",
            "Bearer ${A}",
            "$A",
            "{env:A}",
            "${A}${B:-}",
            "${A:-none}",
        ] {
            assert!(is_reference(text), "{text}");
        }
        for text in [
            "",
            "a",
            "x${A}",
            "${A}x",
            "$a$b",
            "S3cr$t",
            "Bearer x",
            "${A:-summer-rain}",
        ] {
            assert!(!is_reference(text), "{text}");
        }
    }
}
