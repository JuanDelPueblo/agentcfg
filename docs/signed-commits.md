# Sync only signed commits

Your config repo can contain hooks and MCP servers, and both run programs. Someone who can push to the repo can therefore run code on all your machines. This guide makes each machine refuse commits that you didn't sign with your own SSH key.

## Prerequisites

- A machine that already syncs your config repo. See [Get started](get-started.md).
- An SSH key on the machine where you commit. This guide uses `~/.ssh/id_ed25519`.
- Git 2.34 or newer on every machine.

## Sign your commits

Run these commands inside your copy of the config repo. If you use [`agentcfg upload`](upload.md) on a machine, run them there with `git config --global`, because agentcfg has its own copy of the config repo.

1. Tell git to sign with SSH:

   ```sh
   git config gpg.format ssh
   ```

2. Choose the key:

   ```sh
   git config user.signingkey ~/.ssh/id_ed25519.pub
   ```

3. Sign every commit in this repo:

   ```sh
   git config commit.gpgsign true
   ```

4. Create a signed commit and push it:

   ```sh
   git commit --allow-empty -m "Start signing commits" && git push
   ```

## List the keys that you trust

1. On the machine where you commit, print your email address and public key on one line:

   ```sh
   echo "$(git config user.email) $(cat ~/.ssh/id_ed25519.pub)"
   ```

   You'll see a line like this:

   ```
   you@example.com ssh-ed25519 AAAAC3Nza... you@desktop
   ```

2. On each machine that syncs, save that line as `~/.config/agentcfg/allowed_signers`.

3. On each of those machines, open `~/.config/agentcfg/config.toml`. Set these two values, and keep them above the `[homes]` line:

   ```toml
   require_signed = true
   allowed_signers = "~/.config/agentcfg/allowed_signers"
   ```

4. Check that the machine accepts your commit:

   ```sh
   agentcfg sync
   ```

   You'll see:

   ```
   Up to date with commit a463c543
   ```

agentcfg checks only the newest commit. That commit decides the full content of the repo, so an older unsigned commit can't change your machines on its own.

## Troubleshooting

**`Commit ... isn't signed by a trusted key`**

The newest commit has no signature, or its key isn't in `allowed_signers`. Commits that you make on the GitHub website are signed by GitHub and not by you, so they are refused too. Push a new signed commit from your own machine.

**`gpg.ssh.allowedSignersFile needs to be configured` or `Unable to open allowed keys file`**

agentcfg can't find the list of trusted keys. Check that `allowed_signers` is set above the `[homes]` line, and that the file exists at that path.

## Next steps

- Keep a copy of your signing key in a safe place. If you lose it, add the new key to `allowed_signers` on each machine by hand.
- See the [Reference](reference.md) for the other settings.
