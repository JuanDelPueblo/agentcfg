# Use agentcfg with NixOS and Home Manager

This guide installs agentcfg from its flake and lets Home Manager run background sync. It is for NixOS configs that use flakes and Home Manager.

Nix manages only the program and its timer. The config of your agents still comes from your config repo and stays editable. Do not add files such as `~/.claude/settings.json` to your Nix config, because Home Manager turns them into read-only links. The agents could then no longer save their settings, and `agentcfg upload` would have nothing to send.

## Prerequisites

- A NixOS config that uses flakes and the Home Manager module.
- A config repo. See [Create the config repo](get-started.md#create-the-config-repo).

## Add agentcfg to your config

1. Add the input to `flake.nix`:

   ```nix
   inputs.agentcfg = {
     url = "github:JuanDelPueblo/agentcfg";
     inputs.nixpkgs.follows = "nixpkgs";
   };
   ```

2. Turn agentcfg on in your Home Manager settings. This example assumes that your modules get the flake inputs as `inputs`:

   ```nix
   { inputs, ... }:
   {
     imports = [ inputs.agentcfg.homeModules.default ];
     services.agentcfg.enable = true;
   }
   ```

3. If you installed agentcfg before without Nix, delete the old program. Your settings, secrets, and synced config stay, and the new timer replaces the old one:

   ```sh
   rm ~/.local/bin/agentcfg
   ```

4. Rebuild your system:

   ```sh
   sudo nixos-rebuild switch
   ```

   Nix compiles agentcfg, which takes a minute or two.

5. On a new machine, connect it to your config repo. Skip this step if you used agentcfg on this machine before:

   ```sh
   agentcfg init git@github.com:you/agent-config.git --profile desktop --ssh-key ~/.ssh/agentcfg
   ```

6. Check that everything works:

   ```sh
   agentcfg doctor
   ```

   You'll see `Background sync is on.` in the output.

## Options

| Option | Meaning |
|---|---|
| `services.agentcfg.enable` | Installs agentcfg and runs background sync |
| `services.agentcfg.interval` | The time between syncs, such as `"30min"`. The default is `"5min"`. This replaces `interval` in `~/.config/agentcfg/config.toml` |
| `services.agentcfg.package` | The package to use |

The other settings, such as the config repo and the profile, stay in `~/.config/agentcfg/config.toml`. Secrets stay in `~/.config/agentcfg/secrets.env`. Do not put secrets in your Nix config, because every user of the machine can read the Nix store.

## Update agentcfg

`agentcfg update` can't replace a program that Nix manages. Update the input instead:

1. Move the input to the newest version:

   ```sh
   nix flake update agentcfg
   ```

2. Rebuild your system:

   ```sh
   sudo nixos-rebuild switch
   ```

## Keep background sync running after you log out

A server needs this, and a desktop usually doesn't. Add this to your NixOS config, and replace `you` with your user name:

```nix
users.users.you.linger = true;
```

## Troubleshooting

**The old version still runs**

An old copy in `~/.local/bin` can come first in your `PATH`. Find out which copy runs:

```sh
type -a agentcfg
```

Delete the copy in `~/.local/bin`, and open a new terminal.

**`Your Nix config manages background sync. Change it there and rebuild.`**

`agentcfg install-service` doesn't work with the module. Change `services.agentcfg.interval` instead.

**`Couldn't find an installed copy of agentcfg`**

You ran agentcfg with `nix run`, so there is no installed program that a timer could start. Add the module to your config first.

## Next steps

- [Edit your config repo](config-repo.md) to change what your agents get.
- [Upload local changes](upload.md) to send an edit from this machine to the others.
