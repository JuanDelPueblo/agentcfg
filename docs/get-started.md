# Get started

This guide connects one Linux machine to your config repo. Repeat it on every machine that you want to keep in sync.

agentcfg uses these terms:

- A **harness** is a program that runs a coding agent. agentcfg supports Claude Code, Codex, Antigravity, and OpenCode.
- The **config repo** is the git repo that holds your global config.
- A **profile** is a folder in the config repo with extra config for some machines, such as `server`.

## Prerequisites

- A Linux machine with systemd, git, and curl. The processor must be x86-64 or ARM64.
- At least one harness that is installed and signed in. OpenCode must be version 2.
- A GitHub account, or an account with another git host.

## Create the config repo

You only do this part once.

1. Download agentcfg, which includes an example config repo:

   ```sh
   git clone https://github.com/JuanDelPueblo/agentcfg.git
   ```

2. Copy the example:

   ```sh
   cp -R agentcfg/examples/config-repo agent-config
   ```

3. Turn the copy into a git repo:

   ```sh
   git -C agent-config init -b main
   ```

4. Commit the files:

   ```sh
   git -C agent-config add -A && git -C agent-config commit -m "Start my agent config"
   ```

5. Create an empty **private** repo named `agent-config` on GitHub.

6. Push the files. Replace `you` with your GitHub user name:

   ```sh
   git -C agent-config push -u git@github.com:you/agent-config.git main
   ```

## Give the machine access

agentcfg runs in the background, where it can't type a passphrase for you. A deploy key solves this. It is an SSH key that can read one repo and nothing else.

1. Create a key without a passphrase:

   ```sh
   ssh-keygen -t ed25519 -N "" -f ~/.ssh/agentcfg
   ```

2. Show the public half of the key:

   ```sh
   cat ~/.ssh/agentcfg.pub
   ```

   You'll see one line that starts with `ssh-ed25519`.

3. On GitHub, open the config repo, and go to **Settings**, then **Deploy keys**, then **Add deploy key**.

4. Paste the line and save it. Leave **Allow write access** off.

5. Check the access. If ssh asks whether you trust the host, compare the fingerprint with [the ones GitHub publishes](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/githubs-ssh-key-fingerprints) and type `yes`:

   ```sh
   GIT_SSH_COMMAND="ssh -i ~/.ssh/agentcfg -o IdentitiesOnly=yes" git ls-remote git@github.com:you/agent-config.git
   ```

   You'll see a long commit ID, followed by `HEAD`.

## Install agentcfg

If you use NixOS with Home Manager, follow [this guide](nixos.md) instead of the next steps.

1. Run the installer:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/JuanDelPueblo/agentcfg/main/install.sh | sh
   ```

   You'll see:

   ```
   Installed agentcfg 0.1.0 in /home/you/.local/bin
   ```

   If you have Rust 1.89 or newer, you can build it from source instead:

   ```sh
   cargo install --git https://github.com/JuanDelPueblo/agentcfg
   ```

## Connect the machine

1. Start the setup. Use `--profile desktop` on a desktop:

   ```sh
   agentcfg init git@github.com:you/agent-config.git --profile server --ssh-key ~/.ssh/agentcfg
   ```

   You'll see a summary like this:

   ```
   agentcfg will change this machine
   Commit a463c543  ·  Profile server

   Replaced or edited  a backup is kept in ~/.local/state/agentcfg/backups
     ~ ~/.claude/CLAUDE.md      +7 -3 lines
     ~ ~/.claude/settings.json  cleanupPeriodDays 30 to 60

   New
     All agents   instructions
                  1 skill commit-message
                  1 MCP server context7
     Claude Code  1 hook
     Codex        1 hook
     Antigravity  1 hook
     OpenCode     1 setting

   Runs programs on this machine
     Hook        ~/.local/share/agentcfg/hooks/log-session.sh

   Warning: Skipped the MCP server `github`. Set GITHUB_TOKEN in ~/.config/agentcfg/secrets.env.

   2 replaced or edited, 15 new. Apply these changes? [y]es  [n]o  [d]etails
   ```

2. Check the summary. **Replaced or edited** lists the files of yours that would change. **Runs programs on this machine** lists the commands that agents would start. To read every change in full, type `d` and press Enter.

3. Type `y` and press Enter. You'll see:

   ```
   Synced commit a463c543. Settings are in ~/.config/agentcfg/config.toml.
   Background sync runs every 5min.
   ```

4. On a server, keep background sync running after you log out:

   ```sh
   sudo loginctl enable-linger "$(id -un)"
   ```

5. Check that everything works:

   ```sh
   agentcfg doctor
   ```

   You'll see a list like this. Each warning and error says how to fix it:

   ```
   Sync
     OK       Reached the config repo. The newest commit is a463c543.
     Warning  Skipped the MCP server `github`. Set GITHUB_TOKEN in ~/.config/agentcfg/secrets.env.
     OK       Files match the last synced commit.
   Background sync
     OK       Background sync is on.
     OK       Background sync keeps running after you log out.
   Harnesses
     OK       Found `claude`: 2.1.354 (Claude Code)
     OK       Found `codex`: codex-cli 0.179.0
     Warning  Codex is skipping 1 new or changed hook. Open Codex and run /hooks to approve.
     OK       Found `agy`: 1.6.1
     OK       Found `opencode`: opencode v2.6.6
   ```

## Troubleshooting

**`agentcfg: command not found`**

The folder `~/.local/bin` is not in your `PATH`, which is the list of folders where your shell looks for programs. Add this line to `~/.bashrc` or `~/.zshrc`, and open a new terminal:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

**`Couldn't download agentcfg. Check your connection and try again.`**

The machine can't reach GitHub, or no release exists yet. Open the [releases page](https://github.com/JuanDelPueblo/agentcfg/releases) to check. You can build agentcfg from source without a release.

**`Couldn't fetch git@github.com:you/agent-config.git`**

The machine can't read the config repo. Run the `git ls-remote` command from [Give the machine access](#give-the-machine-access). If it also fails, check the URL and the deploy key.

**`Synced, but background sync failed`**

The sync works in your terminal but not in the background. This usually means that git needs your passphrase or your SSH agent. Use a deploy key without a passphrase, and run `agentcfg init` again with `--ssh-key` and `--force`.

**`Synced, but couldn't turn on background sync`**

systemd can't reach your user session. This happens when you switch users with `su` or `sudo`. Log in directly as the user, and then run `agentcfg install-service`.

## Next steps

- [Edit your config repo](config-repo.md) to add your own instructions, skills, and MCP servers.
- [Upload local changes](upload.md) to send the skills, MCP servers, and settings that you already have on this machine to the config repo.
- [Sync only signed commits](signed-commits.md) for extra protection.
