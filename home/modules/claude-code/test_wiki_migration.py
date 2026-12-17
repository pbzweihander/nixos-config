import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("migration", ROOT / "migrate-wiki.py")
migration = importlib.util.module_from_spec(spec)
spec.loader.exec_module(migration)


class MigrationTests(unittest.TestCase):
    def test_missing_profile_merges_general_settings_without_touching_hooks(self):
        original = {"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "echo keep"},
            {"type": "command", "command": "agent-wiki record"},
        ]}]}}
        with tempfile.TemporaryDirectory() as tmp:
            static = Path(tmp) / "static"
            static.write_text('{"cleanupPeriodDays":3650}')
            result = json.loads(subprocess.check_output([
                "jq", "--slurpfile", "static", str(static), "--argjson", "skipWiki", "true",
                "-f", str(ROOT / "merge-settings.jq")], input=json.dumps(original), text=True))
            self.assertEqual(result, {**original, "cleanupPeriodDays": 3650})

    def test_profile_hooks_replace_only_owned_commands(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            static, hooks = root / "static", root / "hooks"
            static.write_text("{}")
            def merge(settings):
                return json.loads(subprocess.check_output([
                    "jq", "--slurpfile", "static", str(static), "--slurpfile", "wikiHooks",
                    str(hooks), "--arg", "wikiBin", "/profile path/bin/agent-wiki",
                    "-f", str(ROOT / "merge-settings.jq")], input=json.dumps(settings), text=True))
            for args in ("record", "remind --hook", "recall --hook", "remind --event", "context --hook"):
                with self.subTest(args=args):
                    owned = {"type": "command", "command": "agent-wiki " + args}
                    foreign = {"type": "command", "command": "echo agent-wiki " + args}
                    hooks.write_text(json.dumps({"SessionStart": [{"hooks": [owned]}]}))
                    result = merge({"hooks": {"SessionStart": [{"hooks": [owned, foreign]}]}})
                    self.assertEqual(merge(result), result)
                    groups = result["hooks"]["SessionStart"]
                    self.assertEqual(groups[0]["hooks"], [foreign])
                    self.assertEqual(groups[1]["hooks"][0]["command"], "'/profile path/bin/agent-wiki' " + args)
                    self.assertEqual(len(groups), 2)

    def test_profile_hook_upgrade_and_removal(self):
        wiki = "/profile path/bin/agent-wiki"
        quoted = f"'{wiki}'"
        commands = ["record", "context --hook", "remind --hook", "recall --hook", "remind --event"]

        def group(binary, args, timeout, matcher):
            return {"matcher": matcher, "hooks": [
                {"type": "command", "command": f"{binary} {arg}", "timeout": timeout}
                for arg in args
            ]}

        foreign = [{"type": "command", "command": command} for command in (
            "echo agent-wiki context --hook", "'/other/bin/agent-wiki' record",
            f"{quoted} remind --hook --custom", f"{quoted} search example",
        )] + [{"type": "prompt", "command": f"{quoted} record"}]
        original = {"hooks": {"PostToolUse": [{"hooks": foreign}]}}
        with tempfile.TemporaryDirectory() as tmp:
            static, hooks = Path(tmp) / "static", Path(tmp) / "hooks"
            static.write_text("{}")

            def merge(settings, desired):
                hooks.write_text(json.dumps(desired))
                return json.loads(subprocess.check_output([
                    "jq", "--slurpfile", "static", str(static), "--slurpfile", "wikiHooks",
                    str(hooks), "--arg", "wikiBin", wiki, "-f", str(ROOT / "merge-settings.jq")
                ], input=json.dumps(settings), text=True))

            old = group("agent-wiki", commands, 5, "Bash")
            first = merge(original, {"PostToolUse": [old], "SessionEnd": [old]})
            self.assertEqual(first["hooks"]["SessionEnd"], [group(quoted, commands, 5, "Bash")])
            desired = {"PostToolUse": [group("agent-wiki", commands, 9, "Write")]}
            updated = merge(first, desired)
            self.assertEqual(updated["hooks"]["PostToolUse"],
                             [{"hooks": foreign}, group(quoted, commands, 9, "Write")])
            self.assertFalse(updated["hooks"].get("SessionEnd"))
            self.assertEqual(merge(updated, desired), updated)
            changed = {"PostToolUse": [group("agent-wiki", ["record --new"], 9, "Write")]}
            replaced = merge(updated, changed)
            self.assertEqual(replaced["hooks"]["PostToolUse"],
                             [{"hooks": foreign}, group(quoted, ["record --new"], 9, "Write")])
            self.assertEqual(merge(replaced, changed), replaced)

    def test_old_only_already_migrated_and_conflicting_directories(self):
        for location in (".local/share", ".local/state", ".cache", "runtime"):
            with self.subTest(location=location), tempfile.TemporaryDirectory() as home:
                base = Path(home) / location
                old, new = base / "claude-wiki", base / "agent-wiki"
                old.mkdir(parents=True)
                (old / "keep").write_text("unchanged content")
                migration.migrate(base)
                self.assertTrue(old.is_symlink())
                self.assertEqual(old.resolve(), new.resolve())
                before = (new / "keep").stat()
                migration.migrate(base)
                self.assertEqual((new / "keep").stat(), before)
                self.assertEqual((old / "keep").read_text(), "unchanged content")
                old.unlink()
                old.mkdir()
                (old / "other").write_text("manual merge required")
                migration.migrate(base)
                self.assertFalse(old.is_symlink())
                self.assertEqual((old / "other").read_text(), "manual merge required")
                self.assertEqual((new / "keep").read_text(), "unchanged content")

    def test_unrelated_symlinks_and_files_are_never_replaced(self):
        with tempfile.TemporaryDirectory() as home:
            base = Path(home)
            old, new = base / "claude-wiki", base / "agent-wiki"
            old.symlink_to("elsewhere")
            migration.migrate(base)
            self.assertEqual(os.readlink(old), "elsewhere")
            old.unlink()
            old.mkdir()
            new.symlink_to("dangling")
            migration.migrate(base)
            self.assertTrue(old.is_dir())
            self.assertEqual(os.readlink(new), "dangling")

    def test_claude_settings_replace_exact_legacy_commands_only(self):
        commands = {
            "SessionStart": ["context"], "UserPromptSubmit": ["remind"],
            "SessionEnd": ["record"], "PostToolUse": ["recall", "remind --event"],
            "PreToolUse": ["recall"], "PreCompact": ["remind --event"],
            "PostToolUseFailure": ["recall", "remind --event"],
        }
        def hook(command):
            return {"type": "command", "command": command}
        def current(cmd):
            return "agent-wiki " + cmd + (" --hook" if cmd in ("context", "remind", "recall") else "")
        static = {"hooks": {event: [{"hooks": [hook(current(cmd))]} for cmd in cmds]
                            for event, cmds in commands.items()}}
        legacy = {"hooks": {event: [{"hooks": [hook("claude-wiki " + cmd)]} for cmd in cmds]
                            for event, cmds in commands.items()}}
        foreign = [hook("echo claude-wiki context"), hook("/custom/claude-wiki context"),
                   {"type": "prompt", "command": "claude-wiki context"}]
        legacy["hooks"]["SessionStart"][0]["hooks"].extend(foreign)
        legacy["permissions"] = {"allow": ["Bash(foreign *)"]}
        with tempfile.TemporaryDirectory() as home:
            config = Path(home) / "static.json"
            config.write_text(json.dumps(static))
            def merge(value):
                return json.loads(subprocess.check_output(
                    ["jq", "--slurpfile", "static", str(config), "-f", str(ROOT / "merge-settings.jq")],
                    input=json.dumps(value), text=True))
            result = merge(legacy)
            self.assertEqual(result["hooks"]["SessionStart"][0]["hooks"], foreign)
            self.assertEqual(result["permissions"], legacy["permissions"])
            for event, cmds in commands.items():
                actual = [h["command"] for g in result["hooks"][event] for h in g["hooks"] if h["type"] == "command"]
                for cmd in cmds:
                    self.assertEqual(actual.count(current(cmd)), 1)
                    self.assertNotIn("claude-wiki " + cmd, actual)
            self.assertEqual(merge(result), result)

    def test_claude_explicit_hooks_replace_previous_agent_commands(self):
        old_commands = {"SessionStart": ["agent-wiki context"],
                        "UserPromptSubmit": ["agent-wiki remind"],
                        "PostToolUse": ["agent-wiki recall", "agent-wiki remind --event"],
                        "SessionEnd": ["agent-wiki record"]}
        def settings(commands):
            return {"hooks": {event: [{"hooks": [{"type": "command", "command": cmd}]} for cmd in cmds]
                              for event, cmds in commands.items()}}
        new_commands = {event: [cmd + " --hook" if cmd in ("agent-wiki context", "agent-wiki remind", "agent-wiki recall") else cmd
                               for cmd in cmds] for event, cmds in old_commands.items()}
        original, static = settings(old_commands), settings(new_commands)
        foreign = {"hooks": [{"type": "command", "command": "echo agent-wiki context"}]}
        original["hooks"]["SessionStart"].append(foreign)
        with tempfile.TemporaryDirectory() as directory:
            config = Path(directory) / "static.json"
            config.write_text(json.dumps(static))
            def merge(value):
                return json.loads(subprocess.check_output(["jq", "--slurpfile", "static", str(config), "-f", str(ROOT / "merge-settings.jq")], input=json.dumps(value), text=True))
            result = merge(original)
            self.assertEqual(merge(result), result)
            for event, commands in new_commands.items():
                actual = [h["command"] for group in result["hooks"][event] for h in group["hooks"]]
                expected = commands + (["echo agent-wiki context"] if event == "SessionStart" else [])
                self.assertCountEqual(actual, expected)


if __name__ == "__main__":
    unittest.main()
