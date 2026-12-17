{
  config,
  lib,
  multiverse,
  pkgs,
  ...
}:
let
  profile = "${homeDir}/.local/state/nix/profiles/agent-wiki";
  resources = "${profile}/share/agent-wiki";
  skill = config.lib.file.mkOutOfStoreSymlink "${resources}/skills/agent-wiki";
  rules = config.lib.file.mkOutOfStoreSymlink "${resources}/rules/agent-wiki.md";
  required = [
    "bin/agent-wiki"
    "bin/claude-wiki"
    "bin/wiki-recap"
  ]
  ++ lib.optionals (config.systemd.user.services ? wiki-embed) [
    "bin/wiki-embed"
    "bin/wiki-embed-client"
  ]
  ++ lib.optional (config.systemd.user.services ? wiki-curator) "bin/wiki-curator";
  profileLinks = pkgs.runCommand "agent-wiki-profile-links" { } ''
    mkdir -p "$out/bin"
    for file in ${lib.escapeShellArgs required}; do
      ln -s "${profile}/$file" "$out/$file"
    done
  '';
  # Claude Code skips the idle notification when the user typed anything since the
  # turn ended, so a short wait stays quiet while they are at the terminal.
  idleNotifThresholdMs = 10000;

  homeDir = config.home.homeDirectory;
  wikiDir = "${config.xdg.dataHome}/agent-wiki";
  legacyWikiDir = "${config.xdg.dataHome}/claude-wiki";

  # Manage the default CLI homes; Orca manages additional accounts.
  configDirs = [ ".claude" ];
  codexConfigDirs = [ ".codex" ];
  settingsMerge =
    pkgs.runCommand "checked-claude-settings.jq"
      {
        nativeBuildInputs = [
          pkgs.python3
          pkgs.jq
        ];
      }
      ''
        cp ${./merge-settings.jq} merge-settings.jq
        cp ${./migrate-wiki.py} migrate-wiki.py
        cp ${./test_wiki_migration.py} test_wiki_migration.py
        python3 -m unittest test_wiki_migration
        cp merge-settings.jq "$out"
      '';
  codexHookPython = pkgs.python3.withPackages (ps: [ ps.tomlkit ]);
  # Linked into ~/.claude only.
  claudeFiles = {
    # User-level rules rather than CLAUDE.md, which stays editable (/memory).
    "rules/agent-wiki.md" = rules;
    "rules/nix.md" = ./rules/nix.md;
    "rules/rust.md" = ./rules/rust.md;
    # One directory only: a second name for the same skill would list it twice; its
    # description keeps "claude-wiki" as a trigger phrase.
    "skills/agent-wiki" = skill;
    # Not installed for now: implementation is delegated to Codex workers through Orca
    # instead. The source stays in ./skills/codex-implement; uncomment to bring it back.
    # "skills/codex-implement" = ./skills/codex-implement;
    # A plugin folder under skills/ loads as a mod (function hooks) in every session.
    "skills/wiki-mod" = ./wiki-mod;
  };
  codexScripts = ".claude/skills/codex-implement/scripts";

  # Merged into ~/.claude/settings.json on activation instead of linked from the store:
  # Claude Code writes that file itself (/config, /model, /permissions).
  settings = {
    # Transcripts are the only raw record of past sessions: `agent-wiki sessions`
    # searches them and the recall benchmark was mined from them. Claude Code deletes
    # them after 30 days unless told otherwise; they grow by roughly 25 GB a year.
    cleanupPeriodDays = 3650;
    # OSC 9 desktop notification plus a BEL; ghostty turns the bell into a sound and
    # a 🔔 on the tab (ghostty.nix). Inside tmux Claude Code wraps the OSC in a DCS
    # passthrough, which tmux.nix allows.
    preferredNotifChannel = "iterm2_with_bell";
    permissions.allow = [
      "Bash(agent-wiki *)"
      "Bash(claude-wiki *)"
      "Read(/${legacyWikiDir}/**)"
      "Edit(/${legacyWikiDir}/**)"
      # a leading `//` marks an absolute path in permission rules
      "Read(/${wikiDir}/**)"
      "Edit(/${wikiDir}/**)"
      # codex-implement detaches its runner, follows it with codex-watch.sh from a watcher
      # subagent's Bash calls, and stops it with codex-stop.sh. Whether `~` is expanded
      # before matching is undocumented, so allow both spellings.
      "Bash(~/${codexScripts}/codex-monitor.sh *)"
      "Bash(${homeDir}/${codexScripts}/codex-monitor.sh *)"
      "Bash(~/${codexScripts}/codex-watch.sh *)"
      "Bash(${homeDir}/${codexScripts}/codex-watch.sh *)"
      "Bash(~/${codexScripts}/codex-stop.sh *)"
      "Bash(${homeDir}/${codexScripts}/codex-stop.sh *)"
      # codex-implement reads codex's JSON event log with jq
      "Bash(jq *)"
      # rules/nix.md has every session lint the Nix code it changes
      "Bash(statix check *)"
    ];

  };
in
{
  home = {
    packages = [ profileLinks ];
    file =
      lib.mapAttrs' (path: source: lib.nameValuePair ".claude/${path}" { inherit source; }) claudeFiles
      // {
        ".agents/skills/agent-wiki".source = skill;
        ".gemini/config/skills/agent-wiki".source = skill;
      };

    activation = {
      agentWikiProfile = lib.hm.dag.entryBefore [ "writeBoundary" ] ''
        for file in ${lib.escapeShellArgs required}; do
          if [ ! -x "${profile}/$file" ]; then
            echo "Install the agent-wiki profile first: missing ${profile}/$file" >&2
            exit 1
          fi
        done
        for file in skills/agent-wiki/SKILL.md rules/agent-wiki.md claude-hooks.json codex-hooks/merge.py antigravity-hooks/merge.py; do
          if [ ! -r "${resources}/$file" ]; then
            echo "Incomplete agent-wiki profile: missing $file" >&2
            exit 1
          fi
        done
      '';
      # Antigravity owns this mutable file. Replace only our named hook entry.
      antigravityWikiHooks = lib.hm.dag.entryAfter [ "linkGeneration" ] ''
        run ${lib.getExe pkgs.python3} "${resources}/antigravity-hooks/merge.py" \
          --wiki "${profile}/bin/agent-wiki" \
          ${lib.escapeShellArg "${homeDir}/.gemini/config/hooks.json"}
      '';

      # Old symlinks keep in-flight sessions and curator git worktrees usable.
      # Profile upgrades alone do not restart services.
      agentWikiMigration = lib.hm.dag.entryBetween [ "linkGeneration" ] [ "writeBoundary" ] ''
        run ${lib.getExe pkgs.python3} ${./migrate-wiki.py} --mv ${lib.getExe' pkgs.coreutils "mv"} \
          ${lib.escapeShellArg config.xdg.dataHome} \
          ${lib.escapeShellArg config.xdg.stateHome} \
          ${lib.escapeShellArg config.xdg.cacheHome} \
          "''${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
      '';

      # Same approach as programs.zed-editor's mutableUserSettings, except that arrays
      # (permission rules, hooks) are unioned instead of replaced, so entries added at
      # runtime survive. Only exact legacy wiki hook commands are removed.
      claudeCodeSettings = lib.hm.dag.entryAfter [ "linkGeneration" ] ''
        for settings in ${lib.escapeShellArgs (map (dir: "${homeDir}/${dir}/settings.json") configDirs)}; do
        if [ -n "''${DRY_RUN_CMD:-}" ] || [ "''${DRY_RUN:-0}" = 1 ]; then
          verboseEcho "Would merge $settings"
          continue
        fi
        [ ! -L "$settings" ] || { warnEcho "Refusing symlink $settings"; continue; }
        dir="$(dirname "$settings")"
        run mkdir -p "$dir"
        (
          set -o pipefail
          tmp="$(mktemp "$dir/.settings.json.XXXXXX")" || exit 1
          trap 'rm -f "$tmp"' EXIT
          input="$settings"
          if [ ! -e "$input" ]; then input=/dev/null; fi
          before="$(sha256sum "$input")"
          if ${lib.getExe pkgs.jq} -s 'if length == 0 then {} elif length == 1 and (.[0] | type) == "object" then .[0] else error("expected one settings object") end' "$input" |
            ${lib.getExe pkgs.jq} --slurpfile static ${
              (pkgs.formats.json { }).generate "claude-code-settings.json" settings
            } --slurpfile wikiHooks "${resources}/claude-hooks.json" --arg wikiBin "${profile}/bin/agent-wiki" -f ${settingsMerge} > "$tmp" &&
            [ -s "$tmp" ] && ${lib.getExe pkgs.jq} -e 'type == "object"' "$tmp" > /dev/null &&
            [ ! -L "$settings" ] && { [ "$input" != /dev/null ] || [ ! -e "$settings" ]; } && [ "$before" = "$(sha256sum "$input")" ]; then
            chmod 600 "$tmp"
            run mv -f "$tmp" "$settings"
          else
            warnEcho "$settings changed or is invalid; not merging Claude Code settings"
          fi
        )
        done

        # The idle notification waits 60 s by default, and the key is read from the global
        # config (.claude.json, which CLAUDE_CONFIG_DIR moves), not from settings.json.
        # Written only when it differs: Claude Code rewrites this file all the time.
        for global in ${
          lib.escapeShellArgs (
            map (
              dir: if dir == ".claude" then "${homeDir}/.claude.json" else "${homeDir}/${dir}/.claude.json"
            ) configDirs
          )
        }; do
        [ -e "$global" ] && [ ! -L "$global" ] || continue
        if [ -n "''${DRY_RUN_CMD:-}" ] || [ "''${DRY_RUN:-0}" = 1 ]; then continue; fi
        if [ "$(${lib.getExe pkgs.jq} '.messageIdleNotifThresholdMs' "$global")" != ${toString idleNotifThresholdMs} ]; then
          (
            tmp="$(mktemp "$(dirname "$global")/.settings.json.XXXXXX")" || exit 1
            trap 'rm -f "$tmp"' EXIT
            before="$(sha256sum "$global")"
            if ${lib.getExe pkgs.jq} '.messageIdleNotifThresholdMs = ${toString idleNotifThresholdMs}' "$global" > "$tmp" &&
              [ -s "$tmp" ] && ${lib.getExe pkgs.jq} -e 'type == "object"' "$tmp" > /dev/null &&
              [ ! -L "$global" ] && [ "$before" = "$(sha256sum "$global")" ]; then
              chmod 600 "$tmp"
              run mv -f "$tmp" "$global"
            else
              warnEcho "$global changed or is invalid; not setting messageIdleNotifThresholdMs"
            fi
          )
        fi
        done
        # Orca and Codex own these mutable files. Merge only marked wiki hooks and
        # their trust state; preserve foreign array positions and AGENTS.md content.
        run ${lib.getExe codexHookPython} "${resources}/codex-hooks/merge.py" \
          --codex ${lib.getExe multiverse.instance.tip.codex} \
          --wiki "${profile}/bin/agent-wiki" \
          --rules "${resources}/rules/agent-wiki.md" \
          ${lib.escapeShellArgs (map (dir: "${homeDir}/${dir}") codexConfigDirs)}
      '';
    };
  };

}
