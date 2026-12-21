# agentcfg

Keeps the global config of your coding agents the same on every Linux desktop and server. You edit
one git repo. A systemd user timer on each machine polls it and writes the native config of
**Claude Code**, **Codex**, **Antigravity** and **OpenCode 2**.

It is made to run next to [T3 Code](https://github.com/pingdotgg/t3code), which starts these CLIs
with your own config, but it does not need it.

## Set up

**1. Make a config repo.** Copy [`examples/config-repo`](examples/config-repo) into a new **private**
repo and edit it.

**2. Install agentcfg** on each machine:

```sh
curl -fsSL https://raw.githubusercontent.com/JuanDelPueblo/agentcfg/main/install.sh | sh
```

Or from source: `cargo install --git https://github.com/JuanDelPueblo/agentcfg`.

**3. Connect the machine.** This shows every change and asks before it writes:

```sh
agentcfg init git@github.com:you/agent-config.git --profile server
```

The timer runs without your terminal, so git must work without a password prompt or an SSH agent.
A read-only deploy key without a passphrase is the simplest way:

```sh
ssh-keygen -t ed25519 -N "" -f ~/.ssh/agentcfg   # add agentcfg.pub to the repo as a deploy key
agentcfg init git@github.com:you/agent-config.git --profile server --ssh-key ~/.ssh/agentcfg
```

On a server, also keep user services running after logout:

```sh
sudo loginctl enable-linger "$(id -un)"
```

## The config repo

```
common/                  every machine
  AGENTS.md              global instructions
  mcp.json               MCP servers, in the usual mcpServers format
  skills/<name>/SKILL.md
  hooks/                 scripts that hooks can call
  claude/                settings.json  hooks.json  extra.md
  codex/                 config.toml    hooks.json  extra.md
  antigravity/           settings.json  hooks.json  extra.md
  opencode/              opencode.json  plugins/    extra.md
desktop/                 same layout, for machines with --profile desktop
server/                  same layout, for machines with --profile server
```

Only `common/` is required, and profile names are up to you. The profile goes on top of `common/`:

| | How layers combine |
|---|---|
| `AGENTS.md`, then `extra.md` | joined, one after the other |
| `skills/` | by skill name, whole skill |
| `mcp.json` | by server name. `{"disabled": true}` alone turns a common server off |
| `claude/hooks.json`, `codex/hooks.json` | all hooks run |
| other JSON and TOML | merged by key, lists are replaced |

### MCP servers and secrets

Write a server once in `mcp.json` with `command`, `args` and `env`, or `url` and `headers`. Never put
a secret in the repo. Use `${NAME}` or `${NAME:-default}`, and set the value on each machine in
`~/.config/agentcfg/secrets.env`:

```sh
GITHUB_TOKEN=ghp_...
```

A server whose variable is not set is skipped with a warning. Values are written into the harness
configs, which are then readable only by you. Variables work only in `mcp.json`.

For options that one harness has, add them to that harness's own file under the same name, such as
`[mcp_servers.github]` with `startup_timeout_sec = 20` in `codex/config.toml`.

### Hooks

Events and tool names differ per harness, so each has its own `hooks.json` in its native format.
Put the scripts in `hooks/` and call them as `${AGENTCFG_HOOKS}/script.sh`. OpenCode has no hooks
file: use a plugin.

- **Codex** skips a new or changed hook until you approve it once per machine with `/hooks`.
  `agentcfg doctor` tells you when that is needed. Editing a script does not need a new approval,
  only changing its entry in `hooks.json` does.
- **Antigravity** hooks run in its app and CLI but not in T3 Code, which gives Antigravity a private
  profile without global hooks.

## What it writes

| | Claude Code | Codex | Antigravity | OpenCode 2 |
|---|---|---|---|---|
| Instructions | `~/.claude/CLAUDE.md` | `~/.codex/AGENTS.md` | `~/.gemini/AGENTS.md` | `~/.config/opencode/AGENTS.md` |
| Skills | `~/.claude/skills` | `~/.agents/skills` | `~/.gemini/config/skills` | `~/.agents/skills` |
| MCP | plugin¹ | `~/.codex/config.toml` | `~/.gemini/config/mcp_config.json` | `opencode.json` |
| Hooks | plugin¹ | `~/.codex/hooks.json` | `~/.gemini/config/hooks.json` | `plugins/` |
| Settings | `~/.claude/settings.json` | `~/.codex/config.toml` | `~/.gemini/antigravity-cli/settings.json` | `opencode.json` |

¹ `~/.claude/skills/agentcfg`, a generated plugin. It avoids `~/.claude.json`, which Claude Code
rewrites all the time. MCP tools are therefore named `mcp__plugin_agentcfg_<server>__<tool>`, which
matters for permission rules.

- **Git wins.** A local edit to something agentcfg manages is undone, and `agentcfg status` lists it.
- **The rest is yours.** In settings files it touches only the keys in your repo, and keeps comments.
  Skills, servers and settings you add locally stay.
- **Removing something from the repo removes it** from each machine, if agentcfg wrote it.
- **Whatever it replaces is backed up** in `~/.local/state/agentcfg/backups`. Single keys it resets in
  a settings file are only listed.
- **A broken commit is not applied.** The last good one stays, and `status` shows the error.

It never restarts a harness. After changing skills or MCP servers, use **Restart agent session** in
T3 Code or start a new session.

With MCP servers configured for Antigravity, T3 Code uses another provider for titles and commit
messages. To leave a harness alone, remove it from `harnesses` in the settings below.

## Commands

| | |
|---|---|
| `agentcfg sync` | update now |
| `agentcfg diff` | show what the next sync would change |
| `agentcfg status` | commit, last sync, warnings, local edits |
| `agentcfg doctor` | check git, the timer, each harness and Codex hook approval |
| `agentcfg install-service` | write the timer again after changing `interval` |

Logs: `journalctl --user -u agentcfg`.

## Settings of a machine

`~/.config/agentcfg/config.toml`, written by `init`:

```toml
remote = "git@github.com:you/agent-config.git"
branch = "main"                      # default: the remote's default branch
profile = "server"
interval = "5min"
ssh_key = "/home/you/.ssh/agentcfg"
require_signed = true                # with allowed_signers, see below
allowed_signers = "/home/you/.config/agentcfg/allowed_signers"
harnesses = ["claude", "codex", "antigravity", "opencode"]

[homes]                              # several Claude or Codex accounts
claude = ["~/.claude", "~/.claude_personal"]
codex = ["~/.codex"]
opencode = "~/.config/opencode"
```

A T3 Code *shadow home* for Codex needs no entry, because it links to the main one.

## Security

**Whoever can push to the config repo can run code on all your machines**, through hooks and MCP
commands. Keep it private, use read-only deploy keys, and protect the branch.

To apply only commits signed with your SSH key, pass
[an allowed-signers file](https://git-scm.com/docs/git-config#Documentation/git-config.txt-gpgsshallowedSignersFile)
to `init` with `--allowed-signers`. Only the newest commit is checked. Commits made on github.com are
signed by GitHub, not by you, so they are refused.

## Remove

```sh
systemctl --user disable --now agentcfg.timer
rm ~/.config/systemd/user/agentcfg.{service,timer} ~/.local/bin/agentcfg
```

The synced config stays. To remove that too, first set `harnesses = []` and run `agentcfg sync`.

## Development

`cargo test` needs only git and ssh-keygen. `tests/harnesses.sh <binary>` checks a synced throwaway
home with the real CLIs. CI also runs `tests/systemd.sh`, and repeats everything weekly with the
newest CLIs. Pushing a tag such as `v0.1.0` publishes a release.
