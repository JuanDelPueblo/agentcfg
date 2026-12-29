# agentcfg

agentcfg keeps the global config of your coding agents the same on all your Linux desktops and servers. It is for people who use Claude Code, Codex, Antigravity, or OpenCode on more than one machine, with or without [T3 Code](https://github.com/pingdotgg/t3code).

You keep instructions, skills, MCP servers, hooks, and settings in one git repo. Each machine checks that repo every five minutes and updates its own config files. You can also change something on one machine and upload it to the repo.

## Quick start

1. Copy [`examples/config-repo`](examples/config-repo) into a new **private** git repo.

2. Install agentcfg on a machine:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/JuanDelPueblo/agentcfg/main/install.sh | sh
   ```

3. Connect the machine to your repo. agentcfg shows what it would change and asks before it writes anything:

   ```sh
   agentcfg init git@github.com:you/agent-config.git
   ```

Anyone who can push to your config repo can run code on all your machines, so keep it private.

## Documentation

- [Get started](docs/get-started.md): set up a desktop or a server, step by step.
- [Use agentcfg with NixOS and Home Manager](docs/nixos.md): install the program and its timer from a flake.
- [Edit your config repo](docs/config-repo.md): add instructions, skills, MCP servers, secrets, and hooks.
- [Upload local changes](docs/upload.md): send an edit, a skill, or an MCP server from one machine to all the others.
- [Sync only signed commits](docs/signed-commits.md): protect your machines if someone gets into your git account.
- [Reference](docs/reference.md): every command, setting, and file location, and how to remove agentcfg.
- [Development](docs/development.md): how agentcfg works, why it was built this way, and how to test it.
