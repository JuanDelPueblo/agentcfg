# Upload local changes

This guide shows how to send a change from one machine to the config repo, so that all your other machines get it. You can upload:

- Edits in files and settings that agentcfg synced, such as `~/.claude/CLAUDE.md`.
- Skills, MCP servers, hooks, plugins, and settings that only exist on this machine.

## Prerequisites

- A machine that already syncs your config repo. See [Get started](get-started.md).
- A git login on that machine that can push to the config repo. agentcfg uses your own login for this, because the deploy key can only read.
- Your name and email address in the git settings of that machine, because every commit needs them:

  ```sh
  git config --global user.name "Your Name"
  git config --global user.email "you@example.com"
  ```

## Upload a change

1. Change something on the machine. For example, edit `~/.claude/CLAUDE.md`, or create a skill in `~/.claude/skills`. Background sync leaves your edit alone until the config repo changes the same file or setting.

2. Start the upload:

   ```sh
   agentcfg upload
   ```

   You'll see the changes on this machine:

   ```
   Changes on this machine
   Commit 4baa678c  ·  Profile desktop

   Edited
      1  ~/.claude/CLAUDE.md      +2 -0 lines
      2  ~/.claude/settings.json  cleanupPeriodDays 60 to 90

   Only on this machine
      3  Skill       release-notes  1 file  Claude Code
      4  MCP server  linear         https://mcp.linear.app/mcp  Codex

   Upload which? [1-4]  [a]ll  [n]one  [d]etails
   ```

3. Type the numbers of the changes that you want to upload, such as `1 3 4`, and press Enter. To read the changes in full first, type `d`.

4. If you chose something new, choose where it goes. Type `c` for all machines, or the letter of your profile for the machines with that profile. An edit always goes back to the file that it came from.

5. Check the list of files that change in the config repo:

   ```
   This changes in the config repo
     ~ common/AGENTS.md                      +2 -0 lines
     ~ common/mcp.json                       +6 -0 lines
     + common/skills/release-notes/SKILL.md  +5 -0 lines

   These values stay on this machine, in ~/.config/agentcfg/secrets.env: LINEAR_TOKEN

   Send this to git@github.com:you/agent-config.git, branch main? [y]es  [n]o  [d]etails
   ```

6. Type `y` and press Enter. You'll see:

   ```
   Uploaded 3 changes in commit 64596d92
   ```

The other agents on this machine get the change right away. Your other machines get it within about five minutes.

## Secrets

agentcfg keeps passwords and tokens out of the config repo:

- **MCP servers.** Secrets in headers, variables, arguments, and URLs move to `~/.config/agentcfg/secrets.env` on this machine. The config repo only gets their names, such as `${LINEAR_TOKEN}`. Add the values to the same file on your other machines, or they skip the server.
- **Everything else.** agentcfg lists an item under **Can't be uploaded** if it contains something that looks like a password or token. Remove the secret, and start the upload again.

agentcfg goes by the names of settings and variables, such as `DB_PASS` or `--api-key`, and by the look of the value. It can't recognize every secret, so read the details before you confirm.

If you change the value of a secret, the change isn't uploaded, because each machine has its own `secrets.env`. Set the new value there on each machine, and then run `agentcfg sync`.

## What isn't uploaded

- State that belongs to one machine, such as the trusted projects and approved tools of Codex.
- Files that you deleted. The next sync brings them back. To remove something from all machines, delete it in the config repo.
- Hidden files, key files such as `*.pem`, and generated folders such as `node_modules`, inside a skill. The list of changes shows what is left out.

## Troubleshooting

**`Couldn't push to git@github.com:you/agent-config.git`**

Your own git login can't write to the config repo. Check it with this command, which sends nothing:

```sh
git push --dry-run git@github.com:you/agent-config.git HEAD:refs/heads/test
```

Run it inside any git repo. If it fails, add an SSH key of your own to your GitHub account.

**`Couldn't combine your changes with newer changes in the config repo`**

Someone changed the same lines in the config repo after the last sync. Nothing was sent. Make the change in your own copy of the config repo instead.

**`Couldn't combine ... with .... Upload one of them at a time.`**

Two of the items that you chose change the same line in different ways. This happens when you edit the instructions of two agents differently. Upload the one that you want to keep.

**`Only a secret changed`**

You changed the value of a secret in the config file of an agent. Set the new value under the same name in `~/.config/agentcfg/secrets.env`, and run `agentcfg sync`.

**`Couldn't create the commit`**

Git can't create a commit on this machine. The rest of the message says why. If your config repo needs signed commits, set up signing with `git config --global`, as [Sync only signed commits](signed-commits.md) describes.

**Claude Code shows an MCP server twice**

Claude Code still has the old entry next to the synced one. Remove the old entry, and replace `linear` with the name of the server:

```sh
claude mcp remove --scope user linear
```

## Next steps

- [Edit your config repo](config-repo.md) explains the files that an upload changes.
- [Reference](reference.md) describes what happens to local files during a sync.
