{ pkgs, inputs, ... }:
{
  imports = [
    ../../home/profiles/basic.nix
    ../../home/profiles/graphical.nix
    ../../home/profiles/gaming.nix

    ../../home/modules/claude-code/wiki-recap
    ../../home/modules/claude-code/wiki-embed
    ../../home/modules/claude-code/wiki-curator
    ../../home/modules/kde.nix
    ../../home/modules/ab9-telemetryd.nix
  ];

  home.file.".links/nix-citizen-wine-astral/bin".source = "${
    inputs.nix-citizen.packages.${pkgs.stdenv.hostPlatform.system}.wine-astral
  }/bin";

  # MOZA AB9 telemetry effects; see home/modules/ab9-telemetryd.nix before arming.
  services.ab9-telemetryd = {
    armed = true;
    # Scales every telemetry effect (0.25..4.0); per-aircraft tweaks go to
    # ~/.config/ab9-ffb/telemetry-overrides.json.
    gain = 0.5;
  };

  programs.fish.functions = {
    orca-ide-stop = ''
      echo "Warning: this kills every Orca terminal and agent session. Run from an external terminal."
      set -l patterns 'app-orca\x2dide@*.service' 'app-orca\x2dide-*.scope' orca-serve.service \
          'orca-daemon-*.scope' 'orca-terminal-host-*.scope' 'orca_pty_*.scope' 'orca_provider_*.scope' 'orca_ptys_*.slice'
      set -l listing (command systemctl --user list-units --all --plain --no-legend $patterns); or return $status
      set -l units (string match -r '^\S+' $listing)
      if not set -q units[1]
          echo "No loaded Orca units."
          return 0
      end
      printf 'Stopping %s\n' $units
      command systemctl --user stop $patterns; or return $status
      command systemctl --user reset-failed $patterns; or return $status
      printf 'Stopped %s\n' $units
    '';
    orca-ide-serve = ''
      set -l active (command systemctl --user list-units --state=active,activating --plain --no-legend \
          'app-orca\x2dide@*.service' 'app-orca\x2dide-*.scope' orca-serve.service); or return $status
      if set -q active[1]
          echo "Orca GUI or serve is already running."
          return 1
      end
      command systemctl --user reset-failed orca-serve.service 2>/dev/null
      command systemd-run --user --unit=orca-serve --property=Type=exec \
          --unsetenv=ORCA_CLI_COMMAND "$HOME/.nix-profile/bin/orca-ide" serve; or return $status
      echo "Follow logs: journalctl --user -u orca-serve -f"
    '';
  };

  i18n.inputMethod.fcitx5.addons = with pkgs; [ fcitx5-mozc ];
}
