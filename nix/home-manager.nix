# A Home Manager module that installs agentcfg and runs background sync.
#
# It doesn't write the config of any agent. Those files come from the config repo and stay
# editable, which files from the Nix store are not.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.agentcfg;
in
{
  options.services.agentcfg = {
    enable = lib.mkEnableOption "agentcfg, which syncs the config of coding agents from a git repo";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "agentcfg.packages.\${system}.default";
      description = "The agentcfg package to use.";
    };

    interval = lib.mkOption {
      type = lib.types.str;
      default = "5min";
      example = "30min";
      description = "The time between two syncs, written as a systemd time span.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    # These two are the same as the files that src/service.rs writes without Nix.
    systemd.user.services.agentcfg = {
      Unit = {
        Description = "Sync coding agent config from a git repo";
        Documentation = "https://github.com/JuanDelPueblo/agentcfg";
        # There is nothing to sync before `agentcfg init`.
        ConditionPathExists = "%h/.config/agentcfg/config.toml";
      };
      Service = {
        Type = "oneshot";
        ExecStart = "${lib.getExe cfg.package} sync";
        # Git and SSH always work. The other folders have programs that the git settings may name,
        # such as a login helper.
        Environment = "PATH=${
          lib.makeBinPath [
            pkgs.git
            pkgs.openssh
          ]
        }:/etc/profiles/per-user/%u/bin:%h/.nix-profile/bin:/run/current-system/sw/bin";
        TimeoutStartSec = "3min";
        Nice = 10;
        NoNewPrivileges = true;
      };
    };

    systemd.user.timers.agentcfg = {
      Unit.Description = "Run agentcfg sync regularly";
      Timer = {
        OnActiveSec = "10s";
        OnUnitInactiveSec = cfg.interval;
        RandomizedDelaySec = "20s";
        AccuracySec = "10s";
      };
      Install.WantedBy = [ "timers.target" ];
    };

    # An earlier install without Nix leaves these files behind. agentcfg wrote them, so they can be
    # replaced. Without this, Home Manager would stop at the link that turns the timer on.
    xdg.configFile =
      lib.genAttrs
        [
          "systemd/user/agentcfg.service"
          "systemd/user/agentcfg.timer"
          "systemd/user/timers.target.wants/agentcfg.timer"
        ]
        (_: {
          force = true;
        });
  };
}
