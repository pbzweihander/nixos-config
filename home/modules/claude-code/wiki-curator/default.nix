{ config, ... }:
{
  systemd.user = {
    services.wiki-curator = {
      Unit.Description = "Curate agent-wiki with preservation and Codex gates";
      Service = {
        Type = "oneshot";
        ExecStart = "${config.home.homeDirectory}/.local/state/nix/profiles/agent-wiki/bin/wiki-curator run";
        Environment = [
          "PATH=%h/.local/state/nix/profiles/agent-wiki/bin:%h/.local/bin:${config.home.profileDirectory}/bin:/run/current-system/sw/bin"
          "XDG_CACHE_HOME=${config.xdg.cacheHome}"
        ];
        Nice = 10;
        TimeoutStartSec = "2h";
      };
    };
    timers.wiki-curator = {
      Unit.Description = "Daily agent-wiki curation";
      Timer = {
        OnCalendar = "*-*-* 04:00:00";
        Persistent = true;
        RandomizedDelaySec = "15min";
      };
      Install.WantedBy = [ "timers.target" ];
    };
  };
}
