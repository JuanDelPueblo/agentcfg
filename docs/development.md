# Development

agentcfg is a small Rust program that systemd starts every few minutes. It does not stay in memory between syncs.

## How a sync works

1. `src/main.rs` takes a lock, so that two syncs never run at the same time. It then reads the settings (`src/config.rs`) and the secrets (`src/secrets.rs`).
2. `src/git.rs` fetches the newest commit and checks it out in `~/.local/share/agentcfg/repo`. If signed commits are required, it checks the signature first.
3. `src/source.rs` reads `common/` and the profile folder, and combines them.
4. `src/harness.rs` turns the result into a plan (`Plan`). The plan lists every file, folder, and settings key that should exist. This step writes nothing, so a commit with a mistake fails here before any file changes.
5. `src/apply.rs` compares the plan with the disk and with the record of the last sync (`State`). It then writes the differences.
6. `src/doc.rs` edits single keys in JSON and TOML files and keeps the comments and the order of the other keys.

These files support the other commands:

- `src/preview.rs` describes the changes for a person: the summary that `agentcfg init` shows, and the details that `agentcfg diff` shows. The plan labels each path with its agent and purpose (`Label`), and the preview uses these labels to group the changes.
- `src/service.rs` installs the systemd timer, unless a Nix config manages it.
- `src/doctor.rs` runs the checks of `agentcfg doctor`.
- `src/upload/` sends local changes to the config repo. `find.rs` collects the changes, `server.rs` translates MCP servers and moves their secrets out, `secret.rs` recognizes secrets, and `mod.rs` asks what to send and makes the commit.
- `src/update.rs` replaces the program with the newest release. It downloads with `curl`, like `install.sh`, so agentcfg needs no library for HTTPS.

If the newest commit can't be fetched or used, the sync goes on with the last good commit. The command still brings back deleted files, but it reports the error and exits with a failure, so the problem shows up in systemd.

## How ownership works

The record of the last sync is in `~/.local/state/agentcfg/state.json`. It holds a hash of every file and key that agentcfg wrote, and never the value itself, because a value can be a secret. The hash answers three questions:

- **May agentcfg delete this?** Only if the record lists it.
- **Did someone edit this?** Only if the hash on disk differs from the recorded hash.
- **Did the config repo change this?** Only if the hash of the new value differs from the recorded hash.

A local edit stays as long as the config repo doesn't change the same item. When both changed, the config repo wins, and the local version goes to the backups.

MCP servers are kept or replaced as a whole. A mix of a local edit and the version from the repo could have both a command and a URL.

Skills and MCP servers are owned as a whole. When the repo removes a server, agentcfg also deletes the keys that the harness added to it. Codex refuses to start when it finds half a server in its config.

## How an upload works

An upload runs the steps of a sync backwards:

1. `find.rs` compares the machine with the last synced commit. Each difference becomes an item with edits of files in the config repo. For example, `~/.codex/AGENTS.md` is joined from several files, so each changed line goes back to the file that it came from.
2. The chosen edits are made in the checkout. agentcfg then builds a plan from the result, so an upload can't break the config repo for the other machines.
3. Git commits the edits on top of the last synced commit and moves that commit onto the newest one. If both changed the same lines, the upload stops and nothing is sent.
4. After the push, a normal sync gives the change to the other agents on the machine.

A secret must never reach the config repo. The secrets of an MCP server move to `secrets.env`, and the repo gets `${NAME}`. Any other text that contains a value from `secrets.env`, or that looks like a secret, can't be uploaded. This is checked for each item, and again for every new line right before the confirmation.

The check goes by names first, because no list of token formats is complete. A header of an MCP server counts as a secret unless it is known to be harmless. A name in the repo is never reused for a second value.

The order of the last steps matters. The new secrets are saved before the push, so an interruption can't leave a server in the config repo without its secret on this machine. After the push, agentcfg records the content that it read at the start, so an edit that you make during the upload still counts as a local edit.

## Design decisions

- **A systemd timer instead of a program that keeps running.** A short run can't leak memory or hang forever, and systemd already handles logs, delays, and restarts.
- **Rust instead of Go or TypeScript.** The `toml_edit` library changes a TOML file without losing comments. The result is also one static file with no other requirements on the machine.
- **Copies instead of symbolic links.** With links, a harness that saves a setting would write into the checkout of the config repo. Antigravity also refuses to follow links that leave its own folder.
- **A generated plugin for Claude Code.** Claude Code stores MCP servers in `~/.claude.json`, together with state that it rewrites all the time. Editing that file could lose data. A plugin in the skills folder can hold MCP servers and hooks without touching it. The cost is longer tool names.
- **A separate copy of the skills for Antigravity.** T3 Code gives Antigravity its own profile, and it adds `~/.gemini/config/skills` to that profile but not `~/.agents/skills`. Listing the shared folder in `skills.json` would also work, but the user may already have their own `skills.json`.
- **Secrets written into the config files.** Not every harness can read environment variables in its MCP config, and T3 Code, a terminal, and systemd each have a different environment. Writing the value works the same everywhere. Files with secrets are readable only by the user.
- **Hooks in each harness's own format.** Events, tool names, and input differ too much to translate them reliably.
- **A short summary before the first sync.** The first version printed every change in full. That was too long to read, and it hid the few files that would be replaced. The summary now shows those files and the programs that can run, and the details are one key away.
- **No control characters in the preview.** Text from the config repo could contain terminal codes that hide a line or move the cursor. The preview replaces them, so that it always shows what will really be written.
- **Upload asks, and never runs in the background.** Hooks and MCP servers run code on every machine, so a person has to confirm what is sent.
- **Upload uses your own git login.** The deploy key stays read-only, so background sync can't change the config repo.
- **Codex hook approval stays with the user.** agentcfg could mark a hook as trusted, but that would switch off a safety check of Codex. `agentcfg doctor` asks Codex which hooks still need approval instead.

## Nix

`flake.nix` offers the package (`nix/package.nix`) and a Home Manager module (`nix/home-manager.nix`). The module writes the same two systemd files as `src/service.rs`, so change both together.

agentcfg recognizes a timer from Nix, because its file is a link into `/nix/store`. It then never writes the systemd files itself. It also never puts a path from the Nix store into a timer of its own, because that path disappears when old versions are deleted.

- **The module doesn't manage the config of the agents.** Files from the Nix store are read-only, but the harnesses save settings into their config files, and `agentcfg upload` depends on local edits.
- **The test has its own flake in `nix/test`.** It needs Home Manager, and an input of the main flake would end up in the lock file of everyone who uses agentcfg.

To check the module in a virtual machine, run this command. It needs hardware virtualization to finish in reasonable time:

```sh
nix build ./nix/test#checks.x86_64-linux.default -L
```

## Test your changes

Run the linters and the tests. They need Rust, git, `ssh-keygen`, `script`, and `shellcheck`:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
shellcheck install.sh tests/*.sh examples/config-repo/common/hooks/*.sh
```

`tests/sync.rs` runs the real program against a temporary home folder and a local git repo. `tests/update.rs` updates a copy of the program, with a fake `curl` that serves releases from a folder.

To check the result with the real harnesses, install `claude`, `codex`, `opencode` (version 2), and `agy`, and then run:

```sh
cargo build
tests/harnesses.sh target/debug/agentcfg
```

This script also uses a temporary home folder. `tests/systemd.sh` tests the real timer. It changes your real home folder, so it runs only in CI.

`.github/workflows/ci.yml` runs all of these for every push to `main` and every pull request. It also runs every Monday, because the newest harness versions can change their config formats.

## Publish a release

1. Set the new version in `Cargo.toml`.

2. Update `Cargo.lock`:

   ```sh
   cargo check
   ```

3. Commit and push the change to `main`.

4. Tag the commit with the same version, and push the tag:

   ```sh
   git tag v0.3.0 && git push origin v0.3.0
   ```

CI tests the tag again, builds the program for x86-64 and ARM64, and publishes the release. `install.sh` always downloads the newest release.
