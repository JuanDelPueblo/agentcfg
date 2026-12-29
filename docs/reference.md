# Reference

## Commands

| Command | What it does |
|---|---|
| `agentcfg init <git-url>` | Sets up the machine, syncs it, and turns on background sync |
| `agentcfg sync` | Syncs now |
| `agentcfg diff` | Shows every change that the next sync would make |
| `agentcfg upload` | Sends changes on this machine to the config repo. See [Upload local changes](upload.md) |
| `agentcfg status` | Shows the last synced commit, warnings, and local edits |
| `agentcfg doctor` | Finds problems with git, background sync, and each harness |
| `agentcfg install-service` | Turns on background sync, or updates it after you change `interval` |
| `agentcfg update` | Updates agentcfg itself to the newest release |

Run `agentcfg init --help` to see the options of `init`.

In the output, `+` marks something new, `~` marks something that changes, and `-` marks something that is removed. The output has colors in a terminal. To turn them off, set the environment variable `NO_COLOR=1`.

To read the log of background sync, run:

```sh
journalctl --user -u agentcfg
```

## Settings

Each machine has its own settings in `~/.config/agentcfg/config.toml`. `agentcfg init` creates the file. A complete example:

```toml
remote = "git@github.com:you/agent-config.git"
branch = "main"
profile = "server"
interval = "5min"
ssh_key = "~/.ssh/agentcfg"
require_signed = true
allowed_signers = "~/.config/agentcfg/allowed_signers"
harnesses = ["claude", "codex", "antigravity", "opencode"]

[homes]
claude = ["~/.claude", "~/.claude_personal"]
codex = ["~/.codex"]
opencode = "~/.config/opencode"
```

| Setting | Meaning |
|---|---|
| `remote` | The git URL of the config repo |
| `branch` | The branch to sync. Without it, agentcfg uses the repo's default branch |
| `profile` | The folder to add on top of `common/` |
| `interval` | The time between syncs. Run `agentcfg install-service` after you change it |
| `ssh_key` | The SSH key that can read the config repo |
| `require_signed` | Whether to refuse commits without a trusted signature. See [Sync only signed commits](signed-commits.md) |
| `allowed_signers` | The file that lists the trusted keys |
| `harnesses` | The harnesses to write config for. Remove a harness from the list to delete its synced config |
| `homes` | The config folders of each harness. Claude Code and Codex can have several, one per account |

A Codex shadow home in T3 Code doesn't need an entry in `homes`, because it links to the main Codex folder.

Secrets for MCP servers go in `~/.config/agentcfg/secrets.env`, with one `NAME=value` per line.

## Files that agentcfg writes

| Harness | Instructions | Skills | MCP servers | Hooks | Settings |
|---|---|---|---|---|---|
| Claude Code | `~/.claude/CLAUDE.md` | `~/.claude/skills/` | `~/.claude/skills/agentcfg/` | `~/.claude/skills/agentcfg/` | `~/.claude/settings.json` |
| Codex | `~/.codex/AGENTS.md` | `~/.agents/skills/` | `~/.codex/config.toml` | `~/.codex/hooks.json` | `~/.codex/config.toml` |
| Antigravity | `~/.gemini/AGENTS.md` | `~/.gemini/config/skills/` | `~/.gemini/config/mcp_config.json` | `~/.gemini/config/hooks.json` | `~/.gemini/antigravity-cli/settings.json` |
| OpenCode | `~/.config/opencode/AGENTS.md` | `~/.agents/skills/` | `~/.config/opencode/opencode.json` | `~/.config/opencode/plugins/` | `~/.config/opencode/opencode.json` |

The folder `~/.claude/skills/agentcfg/` is a Claude Code plugin that agentcfg generates. If you already have an `opencode.jsonc` file, agentcfg edits that one instead of `opencode.json`.

agentcfg stores its own files in these places:

| Path | Contents |
|---|---|
| `~/.config/agentcfg/` | Settings and secrets |
| `~/.local/share/agentcfg/repo/` | A copy of the config repo |
| `~/.local/share/agentcfg/hooks/` | Your hook scripts |
| `~/.local/state/agentcfg/` | A record of what was written, and backups |
| `~/.config/systemd/user/` | The files `agentcfg.service` and `agentcfg.timer`, which run background sync |

## What happens to your own files

- **Settings files that you share with agentcfg.** agentcfg changes only the keys that are in your config repo. Your other keys and your comments stay.
- **Your own skills and MCP servers.** They stay, unless the config repo has one with the same name.
- **Files that existed before the first sync.** agentcfg copies a file to `~/.local/state/agentcfg/backups/` before it replaces it.
- **Local edits to synced files and settings.** They stay until the config repo changes the same file or setting. Then agentcfg copies your version to the backups and replaces it. `agentcfg status` lists the edits that stayed and the ones that were replaced. An MCP server counts as one setting.
- **Synced files and settings that you delete.** The next sync brings them back. To remove one, delete it in the config repo.
- **Things that you remove from the config repo.** agentcfg removes them from each machine if it wrote them.
- **A commit with a mistake.** agentcfg doesn't apply it and keeps the last commit that worked.

## Update agentcfg

agentcfg never updates itself in the background. To update it:

1. Check whether a newer version is available:

   ```sh
   agentcfg update --check
   ```

   ```
   agentcfg 0.1.3 is available. You have 0.1.2. Run `agentcfg update` to install it.
   ```

2. Install it:

   ```sh
   agentcfg update
   ```

   ```
   Updated agentcfg from 0.1.2 to 0.1.3
   ```

If Nix manages agentcfg, update the flake input instead. See [Use agentcfg with NixOS and Home Manager](nixos.md#update-agentcfg).

The command needs `curl`. It checks the download before it replaces the program, and background sync uses the new version from the next sync on.

agentcfg 0.1.1 and older don't have this command. To update them, run the install command from [Get started](get-started.md) again. If you installed agentcfg with cargo, update it with cargo:

```sh
cargo install --git https://github.com/JuanDelPueblo/agentcfg --force
```

## Remove agentcfg

1. To delete the synced config too, set `harnesses = []` in `~/.config/agentcfg/config.toml`, and then run:

   ```sh
   agentcfg sync
   ```

   Skip this step to keep the config as it is now.

2. Turn off background sync:

   ```sh
   systemctl --user disable --now agentcfg.timer
   ```

3. Delete the program and its systemd files:

   ```sh
   rm ~/.local/bin/agentcfg ~/.config/systemd/user/agentcfg.service ~/.config/systemd/user/agentcfg.timer
   ```

The settings, secrets, and backups stay in the folders listed above. Delete those folders if you no longer need them.
