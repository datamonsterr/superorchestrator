import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[1]
RUN = "01a228ba-88b2-765a-a19d-e39ba93f6e0c"
OP = "1795980000000-e493340691f44ef78cb7c05557ac8b6e"
WORKTREE = "repo::/home/a spaced folder"
RUNTIME = "runtime-original"
FAKE = r'''#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path

root = Path(os.environ["TEST_ROOT"])
settings = json.loads((root / "settings.json").read_text())
args = sys.argv[1:]
with (root / "calls.jsonl").open("a") as log:
    log.write(json.dumps({"tool": Path(sys.argv[0]).name, "args": args,
                          "cwd": os.getcwd()}) + "\n")

def reply(result):
    body = {"ok": True, "result": result}
    if settings["runtime"] is not None:
        body["_meta"] = {"runtimeId": settings["runtime"]}
    print(json.dumps(body))

if Path(sys.argv[0]).name == "orca":
    assert args[-3:] == ["--environment", "local", "--json"]
    if args[:2] == ["worktree", "show"]:
        if settings.get("edit_during_preflight"):
            (root / "task notes.md").write_text("workspace changed the input")
        reply({"worktree": {"id": settings["worktree"], "hostId": settings.get("host", "local"),
                            "address": {"environment": "local", "worktree": "id:" + settings["worktree"]}}})
    elif args[:2] == ["agent", "launch"]:
        if settings.get("block_launch"):
            (root / "launch-ready").touch()
            while not (root / "release-launch").exists():
                time.sleep(0.01)
        mode = settings.get("launch_mode")
        if mode == "missing":
            sys.exit(9)
        if mode == "refused":
            print(json.dumps({"ok": False, "error": {"code": "invalid_argument"}}))
            sys.exit(1)
        if mode == "ambiguous" and "--retry-launch" not in args:
            print(json.dumps({"ok": False, "error": {"code": "agent_session_operation_unknown", "data": {
                "operationId": settings["op"], "launchOutcome": "unknown", "launchRequest": {"secret": "PRIVATE"}}}}))
            sys.exit(1)
        reply({"worktreeId": settings["worktree"], "operationId": settings["op"],
               "outcome": {"kind": "structured", "handle": "orca_session_id:chat", "sessionId": "chat"},
               "prompt": {"outcome": settings.get("prompt_outcome", "journaled")}})
    elif args[0] == "status":
        reply({"target": {"kind": "local"}, "runtime": {"reachable": not settings.get("offline"),
               "runtimeId": settings["runtime"], "state": "ready", "appVersion": "1.4.282"}})
    else:
        sys.exit(2)
else:
    assert args.pop(0) == "--json"
    if args[:2] == ["runs", "show"]:
        print(json.dumps({"run_id": settings.get("different_run", args[2]), "state": "succeeded", "result": "done",
                          "recent_events": [{"type": "finish"}], "account": "agy-2"}))
    elif args[:2] == ["runs", "cancel"]:
        print(json.dumps({"ok": True, "run": args[2], "state": settings.get("cancel_result", "cancelled")}))
    elif args[:2] == ["runs", "list"]:
        print(json.dumps([{"id": settings["run"], "state": "running"}]))
    elif args == ["status"]:
        print(json.dumps({"supervisor": {"pid": 42, "stale": False}, "accounts": [
            {"name": "codex-worker", "harness": "codex", "signed_in": "yes", "enabled": True},
            {"name": "agy-2", "harness": "agy", "signed_in": "yes", "enabled": True}]}))
    elif args == ["levels", "list"]:
        print(json.dumps({"levels": [{"models": [
            {"harness": "codex", "model": "gpt-6.2-sol", "state": "on", "ref": "codex/gpt-6.2-sol/medium"},
            {"harness": settings.get("old_harness", "codex"),
             "model": settings.get("old_model", "gpt-6.1-sol"), "state": settings.get("old_route", "off"),
             "ref": settings.get("old_ref", "codex/gpt-6.1-sol/medium")}]}]}))
    else:
        sys.exit(2)
'''


class BridgeTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.state = self.root / "state"
        self.spec = self.root / "task notes.md"
        self.prompt = '--first line\nUse "quotes", `touch ESCAPED` and $(touch SUBSTITUTED).\n日本語\n'
        self.spec.write_text(self.prompt)
        for name in ("orca", "superorchestrator"):
            command = self.root / name
            command.write_text(FAKE)
            command.chmod(0o755)
        self.command = [sys.executable, str(ROOT / "so-orca"), "--state-dir", str(self.state),
                        "--orca", str(self.root / "orca"), "--superorchestrator",
                        str(self.root / "superorchestrator")]
        self.env = dict(os.environ, TEST_ROOT=str(self.root), ORCA_ENVIRONMENT="paired")
        self.settings()

    def settings(self, **changes):
        (self.root / "settings.json").write_text(json.dumps(dict(
            {"runtime": RUNTIME, **changes}, run=RUN, op=OP, worktree=WORKTREE)))

    def call(self, *args):
        return subprocess.run([*self.command, *args], cwd=self.root, env=self.env,
                              capture_output=True, text=True, timeout=10)

    def launches(self):
        return [entry for entry in self.calls() if entry["args"][:2] == ["agent", "launch"]]

    def calls(self):
        path = self.root / "calls.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def launch_args(self, stable_id="ticket-42"):
        return ["launch", "--id", stable_id, "--worktree", "path:/home/a spaced folder",
                "--spec-file", str(self.spec)]

    def test_argv_snapshot_and_changed_retry(self):
        self.settings(edit_during_preflight=True)
        first = self.call(*self.launch_args())
        self.assertEqual(first.returncode, 0, first.stderr + first.stdout)
        data = json.loads(first.stdout)
        self.assertEqual(data["state"], "launched")
        job = self.state / "ticket-42"
        self.assertEqual((job / "spec.md").read_text(), self.prompt)
        self.assertEqual(job.stat().st_mode & 0o777, 0o700)
        self.assertEqual((job / "launch.json").stat().st_mode & 0o777, 0o600)
        argv = self.launches()[0]["args"]
        self.assertEqual(argv[:12], ["agent", "launch", "--agent", "codex", "--worktree", "id:" + WORKTREE,
                                     "--surface", "chat", "--model", "gpt-6.2-sol", "--effort", "medium"])
        self.assertTrue(argv[argv.index("--prompt") + 1].endswith(self.prompt))
        self.assertFalse((self.root / "ESCAPED").exists())
        self.assertFalse((self.root / "SUBSTITUTED").exists())
        changed = self.call(*self.launch_args())
        self.assertNotEqual(changed.returncode, 0)
        self.assertIn("different arguments or spec", changed.stderr)
        self.spec.write_text(self.prompt)
        repeated = self.call(*self.launch_args())
        self.assertEqual(repeated.returncode, 0)
        self.assertEqual(json.loads(repeated.stdout), data)
        self.assertEqual(len(self.launches()), 1)

    def test_concurrent_calls_never_launch_same_id_twice(self):
        self.settings(block_launch=True)
        with subprocess.Popen([*self.command, *self.launch_args()], cwd=self.root, env=self.env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as first:
            try:
                deadline = time.monotonic() + 5
                while not (self.root / "launch-ready").exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertTrue((self.root / "launch-ready").exists())
                second = self.call(*self.launch_args())
                self.assertNotEqual(second.returncode, 0)
                self.assertIn("in progress", second.stderr)
            finally:
                (self.root / "release-launch").touch()
                stdout, stderr = first.communicate(timeout=5)
            self.assertEqual(first.returncode, 0, stdout + stderr)
        self.assertEqual(self.call(*self.launch_args()).returncode, 0)
        self.assertEqual(len(self.launches()), 1)

    def test_unknown_and_explicit_replay_use_same_snapshot_and_operation(self):
        self.settings(launch_mode="ambiguous")
        first = self.call(*self.launch_args())
        self.assertNotEqual(first.returncode, 0)
        record = json.loads(first.stdout)
        self.assertEqual(record["state"], "outcome_unknown")
        self.assertEqual(record["operation_id"], OP)
        self.assertEqual(record["orca_runtime_id"], RUNTIME)
        self.assertNotIn("PRIVATE", (self.state / "ticket-42" / "launch.json").read_text())
        self.assertNotEqual(self.call(*self.launch_args()).returncode, 0)
        self.assertEqual(len(self.launches()), 1)
        wrong = self.call("launch", "--id", "ticket-42", "--retry-launch", OP[:-2] + "aa")
        self.assertNotEqual(wrong.returncode, 0)
        self.spec.unlink()
        recovery = self.call("launch", "--id", "ticket-42", "--retry-launch", OP)
        self.assertEqual(recovery.returncode, 0, recovery.stdout + recovery.stderr)
        initial, replay = self.launches()
        self.assertEqual(initial["cwd"], replay["cwd"])
        self.assertEqual(initial["args"][:-3], replay["args"][:-5])
        self.assertEqual(replay["args"][-5:-3], ["--retry-launch", OP])
        self.assertEqual(self.calls()[-2]["args"], ["status", "--environment", "local", "--json"])

    def test_local_receipt_reads_and_repeated_requests_require_an_intact_snapshot(self):
        result = self.call(*self.launch_args())
        self.assertEqual(result.returncode, 0, result.stderr)
        snapshot = self.state / "ticket-42" / "spec.md"
        self.settings(runtime="changed-runtime", offline=True)
        self.assertEqual(self.call("show", "--launch", "ticket-42").returncode, 0)
        self.assertEqual(self.call(*self.launch_args()).returncode, 0)
        snapshot.write_text("corrupt")
        for message in ("spec snapshot changed", "spec snapshot is missing"):
            with self.subTest(message=message):
                for argv in (("show", "--launch", "ticket-42"), self.launch_args()):
                    result = self.call(*argv)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(message, result.stderr)
                snapshot.unlink(missing_ok=True)
        self.assertEqual(len(self.calls()), 2)

    def test_replay_refuses_changed_unavailable_or_unrecorded_runtime(self):
        self.env.pop("ORCA_USER_DATA_PATH", None)
        self.settings(launch_mode="ambiguous")
        result = self.call(*self.launch_args())
        record = json.loads(result.stdout)
        self.assertEqual(record["orca_runtime_id"], RUNTIME)
        self.assertIsNone(record["orca_user_data_path"])
        record_path = self.state / "ticket-42" / "launch.json"
        saved = record_path.read_text()
        self.env.update(HOME=str(self.root / "other-home"), XDG_CONFIG_HOME=str(self.root / "other-config"))
        replay = ["launch", "--id", "ticket-42", "--retry-launch", OP]
        for settings in ({"runtime": "changed-runtime"}, {"offline": True}, {"runtime": None}):
            with self.subTest(settings=settings):
                self.settings(launch_mode="ambiguous", **settings)
                result = self.call(*replay)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Reconcile the launch manually", result.stderr)
                self.assertEqual(self.calls()[-1]["args"], ["status", "--environment", "local", "--json"])
        self.assertEqual(record_path.read_text(), saved)
        original = json.loads(saved)
        original.pop("orca_runtime_id")
        record_path.write_text(json.dumps(original))
        result = self.call(*replay)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("original Orca runtime is unverified", result.stderr)
        self.assertEqual(len(self.launches()), 1)

    def test_workspace_preflight_requires_runtime_identity(self):
        self.settings(runtime=None)
        result = self.call(*self.launch_args())
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did not identify the local runtime", json.loads(result.stdout)["error"])
        self.assertFalse(self.launches())

    def test_missing_receipt_refusal_and_unconfirmed_prompt_are_nonzero(self):
        for mode, prompt, state in (("missing", "journaled", "outcome_unknown"),
                                    ("refused", "journaled", "failed"),
                                    (None, "delivery-unconfirmed", "outcome_unknown")):
            self.settings(launch_mode=mode, prompt_outcome=prompt)
            stable_id = mode or "prompt"
            with self.subTest(stable_id=stable_id):
                result = self.call(*self.launch_args(stable_id))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(json.loads(result.stdout)["state"], state)
                self.assertNotEqual(self.call("show", "--launch", stable_id).returncode, 0)
        self.assertEqual(len(self.launches()), 3)

    def test_interrupted_and_corrupt_records_prevent_new_launch(self):
        self.settings(launch_mode="missing")
        first = self.call(*self.launch_args())
        self.assertNotEqual(first.returncode, 0)
        path = self.state / "ticket-42" / "launch.json"
        raw = json.loads(path.read_text())
        raw["state"] = "in_flight"
        path.write_text(json.dumps(raw))
        result = self.call(*self.launch_args())
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout)["error"], "interrupted_without_receipt")
        for malformed in ("null", "{}", '{"id":"ticket-42","state":"prepared"}', "{"):
            with self.subTest(malformed=malformed):
                path.write_text(malformed)
                self.assertNotEqual(self.call(*self.launch_args()).returncode, 0)
                self.assertEqual(path.read_text(), malformed)
        path.unlink()
        self.assertNotEqual(self.call(*self.launch_args()).returncode, 0)
        self.assertFalse(path.exists())
        self.assertEqual(len(self.launches()), 1)

    def test_reject_implicit_and_remote_workspaces(self):
        result = self.call("launch", "--id", "implicit", "--worktree", "current", "--spec-file", str(self.spec))
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.calls())
        self.settings(host="ssh-target")
        result = self.call(*self.launch_args())
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("invalid_workspace", result.stdout)
        self.assertFalse(self.launches())

    def test_native_run_wrappers_verify_exact_id_and_stop_receipt(self):
        self.assertEqual(json.loads(self.call("show", "--run", RUN).stdout)["account"], "agy-2")
        self.assertEqual(json.loads(self.call("read", "--run", RUN).stdout)["result"], "done")
        self.assertEqual(self.call("stop", "--run", RUN).returncode, 0)
        self.assertEqual(self.call("list", "--all").returncode, 0)
        self.assertEqual([entry["args"] for entry in self.calls()], [
            ["--json", "runs", "show", RUN], ["--json", "runs", "show", RUN],
            ["--json", "runs", "cancel", RUN], ["--json", "runs", "list", "--all"]])
        self.assertNotEqual(self.call("stop", "--run", RUN[:8]).returncode, 0)
        self.assertEqual(len(self.calls()), 4)
        self.settings(cancel_result="succeeded", different_run="some-other-run")
        stop = self.call("stop", "--run", RUN)
        self.assertNotEqual(stop.returncode, 0)
        self.assertEqual(json.loads(stop.stdout)["state"], "succeeded")
        self.assertNotEqual(self.call("read", "--run", RUN).returncode, 0)

    def test_doctor_checks_reachability_routes_and_profile_flags(self):
        config = self.root / "profile.json"
        profile = {"command": str(self.root / "superorchestrator"), "args": ["mcp"]}
        config.write_text(json.dumps({"mcpServers": {"superorchestrator": profile}}))
        command = ["doctor", "--profile-config", str(config)]
        healthy = self.call(*command)
        self.assertEqual(healthy.returncode, 0, healthy.stdout + healthy.stderr)
        self.settings(offline=True, old_route="on")
        for flag, value in (("disabled", True), ("enabled", False)):
            config.write_text(json.dumps({"mcpServers": {"superorchestrator": {**profile, flag: value}}}))
            result = self.call(*command)
            self.assertNotEqual(result.returncode, 0)
            failed = {row["check"] for row in json.loads(result.stdout)["checks"] if not row["ok"]}
            self.assertEqual(failed, {"orca", "configured_routes", "profile_mcp"})

    def test_doctor_refuses_provider_qualified_gpt_6_1_in_another_harness(self):
        config = self.root / "profile.toml"
        config.write_text(f'[mcp_servers.superorchestrator]\ncommand = "{self.root / "superorchestrator"}"\nargs = ["mcp"]\n')
        ref = "opencode/openai/gpt-6.1-sol"
        self.settings(old_harness="opencode", old_model="openai/gpt-6.1-sol", old_route="on", old_ref=ref)
        result = self.call("doctor", "--profile-config", str(config))
        self.assertNotEqual(result.returncode, 0)
        routes = next(row for row in json.loads(result.stdout)["checks"] if row["check"] == "configured_routes")
        self.assertFalse(routes["ok"])
        self.assertEqual(routes["detail"]["active_gpt_6_1"], [ref])

    def test_doctor_requires_the_selected_executable_and_an_mcp_invocation(self):
        config = self.root / "profile.json"
        program = self.root / "superorchestrator"
        alias = self.root / "so-alias"
        alias.symlink_to(program)
        for command, argv, expected in ((alias, ["mcp", "--config-dir", "/shared/orchestrator"], True),
                                        ("/bin/true", ["mcp"], False),
                                        (program, ["status", "mcp"], False),
                                        (program, ["mcp", "--help"], False)):
            with self.subTest(command=command, argv=argv):
                config.write_text(json.dumps({"mcpServers": {"superorchestrator": {
                    "command": str(command), "args": argv}}}))
                result = self.call("doctor", "--profile-config", str(config))
                self.assertEqual(result.returncode, 0 if expected else 1, result.stderr)
                profile = next(row for row in json.loads(result.stdout)["checks"] if row["check"] == "profile_mcp")
                self.assertIs(profile["ok"], expected)

    def test_installer_is_scoped_and_preserves_existing_files(self):
        bin_dir, skills_dir = self.root / "bin", self.root / "skills"
        bin_dir.mkdir()
        (bin_dir / "unrelated").write_text("keep")
        command = [sys.executable, str(ROOT / "install.py"), "--bin-dir", str(bin_dir),
                   "--skills-dir", str(skills_dir)]
        for _ in range(2):
            result = subprocess.run(command, capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.access(bin_dir / "so-orca", os.X_OK))
        self.assertTrue((skills_dir / "so-orca/SKILL.md").is_file())
        self.assertEqual((bin_dir / "unrelated").read_text(), "keep")
        (bin_dir / "so-orca").write_text("my own tool")
        result = subprocess.run(command, capture_output=True, text=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual((bin_dir / "so-orca").read_text(), "my own tool")

    def test_installer_refuses_a_symlink_or_file_at_skill_directory(self):
        bin_dir, skills_dir = self.root / "bin", self.root / "skills"
        unrelated = self.root / "unrelated"
        unrelated.mkdir()
        skill_dir = skills_dir / "so-orca"
        skills_dir.mkdir()
        command = [sys.executable, str(ROOT / "install.py"), "--bin-dir", str(bin_dir),
                   "--skills-dir", str(skills_dir)]
        for target in (unrelated, self.root / "missing-target", None):
            with self.subTest(target=target):
                if target is None:
                    skill_dir.write_text("existing skill dir occupant")
                else:
                    skill_dir.symlink_to(target, target_is_directory=True)
                result = subprocess.run(command, capture_output=True, text=True, timeout=5)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Refusing to install", result.stderr)
                self.assertFalse(bin_dir.exists())
                self.assertEqual(list(unrelated.iterdir()), [])
                skill_dir.unlink()


if __name__ == "__main__":
    unittest.main()
