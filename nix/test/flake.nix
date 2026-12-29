# Boots a small NixOS machine with the Home Manager module and checks the real timer. This is a
# flake of its own, so that Home Manager isn't an input for everyone who uses agentcfg.
#
#   nix build ./nix/test#checks.x86_64-linux.default
{
  inputs = {
    agentcfg.url = "path:../..";
    nixpkgs.follows = "agentcfg/nixpkgs";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      agentcfg,
      nixpkgs,
      home-manager,
      ...
    }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
    in
    {
      checks.${system}.default = pkgs.testers.runNixOSTest {
        name = "agentcfg";

        nodes.machine = {
          imports = [ home-manager.nixosModules.home-manager ];
          users.users.alice = {
            isNormalUser = true;
            uid = 1000;
            linger = true;
          };
          environment.systemPackages = [ pkgs.git ];
          home-manager = {
            useGlobalPkgs = true;
            useUserPackages = true;
            backupFileExtension = "before-nix";
            users.alice = {
              imports = [ agentcfg.homeModules.default ];
              home.stateVersion = "26.11";
              services.agentcfg = {
                enable = true;
                interval = "5s";
              };
            };
          };
        };

        testScript = ''
          def alice(command):
              return f"su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; {command}'"

          def commit(message):
              machine.succeed(alice(
                  f"cd repo && git add -A && git -c user.name=t -c user.email=t@t commit -qm {message}"
              ))

          machine.wait_for_unit("multi-user.target")
          machine.wait_for_unit("agentcfg.timer", "alice")

          with subtest("the service waits quietly until the machine is set up"):
              machine.succeed(alice("systemctl --user start agentcfg.service"))
              machine.fail(alice("systemctl --user is-failed agentcfg.service"))
              machine.fail(alice("test -e .claude/CLAUDE.md"))

          machine.succeed("cp -r ${../../examples/config-repo} /home/alice/repo")
          machine.succeed("chmod -R u+w /home/alice/repo && chown -R alice /home/alice/repo")
          machine.succeed(alice("git init -q -b main repo"))
          commit("first")

          with subtest("init uses the timer from Nix and leaves its files alone"):
              out = machine.succeed(alice("agentcfg init repo --profile desktop --yes 2>&1"))
              assert "Your Nix config manages it" in out, out
              for unit in ["agentcfg.service", "agentcfg.timer"]:
                  real = machine.succeed(alice(f"readlink -f .config/systemd/user/{unit}"))
                  assert real.startswith("/nix/store/"), real
              out = machine.fail(alice("agentcfg install-service 2>&1"))
              assert "Your Nix config manages background sync" in out, out

          with subtest("the timer applies a new commit"):
              machine.succeed(alice("echo from-the-timer >> repo/common/AGENTS.md"))
              commit("second")
              machine.wait_until_succeeds(alice("grep -q from-the-timer .claude/CLAUDE.md"))

          with subtest("the config of the agents stays editable"):
              machine.succeed(alice("test -f .claude/settings.json -a ! -L .claude/settings.json"))
              machine.succeed(alice("echo mine >> .codex/AGENTS.md"))
              machine.succeed(alice("systemctl --user start agentcfg.service"))
              out = machine.succeed(alice("agentcfg status"))
              assert "~/.codex/AGENTS.md" in out, out

          with subtest("a rebuild takes over the files of an earlier install"):
              units = ".config/systemd/user"
              machine.succeed(alice("systemctl --user stop agentcfg.timer"))
              machine.succeed(alice(f"rm {units}/agentcfg.* {units}/timers.target.wants/agentcfg.timer"))
              for unit in ["agentcfg.service", "agentcfg.timer"]:
                  machine.succeed(alice(f"echo old > {units}/{unit}"))
              machine.succeed(alice(
                  f"ln -s /home/alice/{units}/agentcfg.timer {units}/timers.target.wants/agentcfg.timer"
              ))
              machine.succeed("systemctl restart home-manager-alice.service")
              for path in ["agentcfg.service", "agentcfg.timer", "timers.target.wants/agentcfg.timer"]:
                  real = machine.succeed(alice(f"readlink -f {units}/{path}"))
                  assert real.startswith("/nix/store/"), f"{path}: {real}"
              machine.succeed(alice("systemctl --user daemon-reload"))
              machine.succeed(alice("systemctl --user restart agentcfg.timer"))

          out = machine.execute(alice("agentcfg doctor 2>&1"))[1]
          assert "Background sync is on." in out, out
        '';
      };
    };
}
