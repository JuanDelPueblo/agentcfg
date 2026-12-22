# Edit your config repo

This guide shows how to change the config that all your machines share. Every change works the same way: edit a file, commit, and push. Each machine picks it up within about five minutes.

You can also make a change on one machine first and then send it to the config repo. See [Upload local changes](upload.md).

## Prerequisites

- A config repo that at least one machine syncs. See [Get started](get-started.md).
- A copy of the config repo on the machine where you edit it. The commands below run inside that folder.

## How the repo is organized

The `common/` folder applies to every machine and is required. A profile is a folder next to it with the same layout, such as `server/`. A machine that uses a profile gets that folder on top of `common/`.

Each of these folders can contain:

| Path | Contents |
|---|---|
| `AGENTS.md` | Instructions for every harness |
| `skills/` | One folder per skill, each with a `SKILL.md` file |
| `mcp.json` | MCP servers, which give agents extra tools |
| `hooks/` | Scripts that your hooks run |
| `claude/` | `settings.json`, `hooks.json`, and `extra.md` for Claude Code |
| `codex/` | `config.toml`, `hooks.json`, and `extra.md` for Codex |
| `antigravity/` | `settings.json`, `hooks.json`, and `extra.md` for Antigravity |
| `opencode/` | `opencode.json`, `extra.md`, and a `plugins/` folder for OpenCode |

Every file is optional. The `extra.md` files hold instructions for one harness only.

When both `common/` and the profile have the same item, agentcfg combines them:

| Item | Result |
|---|---|
| `AGENTS.md` and `extra.md` | The texts are joined |
| A skill | The profile's skill replaces the whole common skill |
| An MCP server | The profile's server replaces the common server |
| `claude/hooks.json` and `codex/hooks.json` | All hooks run |
| Other settings files | They are merged key by key. A list in the profile replaces the common list |

## Change the instructions

1. Open `common/AGENTS.md` and edit the text.

2. Commit and push:

   ```sh
   git commit -am "Update the instructions" && git push
   ```

3. Update a machine now instead of waiting:

   ```sh
   agentcfg sync
   ```

   You'll see the files that changed:

   ```
     ~ Update ~/.claude/CLAUDE.md
     ~ Update ~/.codex/AGENTS.md
     ~ Update ~/.config/opencode/AGENTS.md
     ~ Update ~/.gemini/AGENTS.md
   ```

## Add a skill

A skill is a folder with instructions that an agent loads when a task needs them.

1. Create the folder. Replace `release-notes` with the name of your skill:

   ```sh
   mkdir -p common/skills/release-notes
   ```

2. Create `common/skills/release-notes/SKILL.md`. The description tells the agent when to use the skill:

   ```markdown
   ---
   name: release-notes
   description: Write release notes. Use when asked to prepare a release.
   ---

   List the changes since the last git tag, grouped by feature and fix.
   ```

3. Commit and push:

   ```sh
   git add common/skills && git commit -m "Add the release notes skill" && git push
   ```

## Add an MCP server

You describe a server once, and agentcfg writes it in the format of each harness.

1. Open `common/mcp.json` and add the server. Use `command`, `args`, and `env` for a program that runs on the machine. Use `url` and `headers` for a remote server:

   ```json
   {
     "mcpServers": {
       "playwright": {
         "command": "npx",
         "args": ["-y", "@playwright/mcp@latest"]
       },
       "github": {
         "url": "https://api.githubcopilot.com/mcp/",
         "headers": { "Authorization": "Bearer ${GITHUB_TOKEN}" }
       }
     }
   }
   ```

   Never write a password or token in this file. Write a name such as `${GITHUB_TOKEN}` instead. You can also give a fallback value: `${MODE:-fast}` becomes `fast` when `MODE` isn't set.

2. Commit and push:

   ```sh
   git commit -am "Add MCP servers" && git push
   ```

3. On each machine, open `~/.config/agentcfg/secrets.env` and add the value:

   ```sh
   GITHUB_TOKEN=your-token
   ```

4. Sync the machine:

   ```sh
   agentcfg sync
   ```

agentcfg skips a server when one of its values is missing, and shows a warning. The value ends up in the config files of the harnesses, and only your user account can read those files.

To turn off a common server for one profile, add this to `mcp.json` in the profile's folder:

```json
{ "mcpServers": { "playwright": { "disabled": true } } }
```

To use an option that only one harness has, put it in that harness's own settings file under the same server name. This example goes in `common/codex/config.toml`:

```toml
[mcp_servers.github]
startup_timeout_sec = 20
```

## Add a hook

A hook is a command that a harness runs at a certain moment, such as the start of a session. Each harness has its own events and tool names, so each one has its own `hooks.json` in its own format.

1. Save your script in `common/hooks/`, for example as `common/hooks/notify.sh`.

2. Make the script executable:

   ```sh
   chmod +x common/hooks/notify.sh
   ```

3. Add the hook to the `hooks.json` file of a harness. agentcfg replaces `${AGENTCFG_HOOKS}` with the folder that holds your scripts on each machine. This example for `common/claude/hooks.json` runs the script when Claude Code finishes a reply:

   ```json
   {
     "hooks": {
       "Stop": [
         { "hooks": [{ "type": "command", "command": "${AGENTCFG_HOOKS}/notify.sh" }] }
       ]
     }
   }
   ```

4. Commit and push:

   ```sh
   git add common && git commit -m "Add a notification hook" && git push
   ```

5. If you added a Codex hook, open Codex on each machine and run `/hooks` to approve it. Codex skips a hook until you do this. You need to approve it again only when its entry in `hooks.json` changes, not when the script changes.

Two harnesses work differently:

- **Antigravity** runs the hooks from your config repo in its own app and command-line program. They don't run inside T3 Code by default, because T3 Code gives Antigravity a separate profile without your global `hooks.json`. Hooks in a project's own `.agents/hooks.json` file do run inside T3 Code, so put a hook there if a project depends on it.
- **OpenCode** has no hooks file. Put a plugin in `common/opencode/plugins/` instead.

To block a tool call in Antigravity, a `PreToolUse` hook must exit with code 0 and print a decision:

```json
{ "decision": "deny", "reason": "This file is generated." }
```

The tools that change files are named `write_file` and `edit_file`. The hook receives the path of the file in `toolCall.args.Path`.

## Troubleshooting

**A change doesn't show up in a running session**

Most harnesses read skills and MCP servers when a session starts. Start a new session, or run **Restart agent session** from the command palette in T3 Code.

**`Couldn't apply commit`**

The newest commit has a mistake, and the message says where. The machine keeps the last commit that worked. Fix the file, commit, and push again.

**`Ignored ... Check the spelling.`**

agentcfg doesn't know a file or folder with that name. Compare it with the table in [How the repo is organized](#how-the-repo-is-organized).

**A local edit disappeared**

A local edit stays until the config repo changes the same file or setting. Then the config repo wins. Run `agentcfg status` to see what was replaced. Your version is in `~/.local/state/agentcfg/backups`. To keep your next edit, [upload it](upload.md).

**One machine doesn't get a change**

That machine may have a local edit of the same item from before. Run `agentcfg status` on it to see its local edits.

**Claude Code asks for permission for an MCP tool that you already allowed**

Claude Code uses a longer name for the tools of synced servers. In a permission rule, write `mcp__plugin_agentcfg_github__get_issue` instead of `mcp__github__get_issue`.

**T3 Code stopped using Antigravity for titles and commit messages**

T3 Code does this when its Antigravity profile has an MCP server or a hook. Your global MCP servers are part of that profile. T3 Code uses another provider for these texts instead.

## Next steps

- [Upload local changes](upload.md) sends edits from a machine to the config repo.
- [Reference](reference.md) lists the files that agentcfg writes on each machine.
- [Sync only signed commits](signed-commits.md) limits who can change your machines.
