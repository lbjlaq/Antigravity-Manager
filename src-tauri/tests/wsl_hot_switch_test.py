import contextlib
import fcntl
import importlib.util
import json
import os
from pathlib import Path
import signal
import stat
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from types import SimpleNamespace
import unittest
from unittest import mock

# Direct execution and unittest discovery must not create production __pycache__.
sys.dont_write_bytecode = True
HELPER_PATH = Path(__file__).resolve().parents[1] / "src/modules/wsl_hot_switch.py"
SPEC = importlib.util.spec_from_file_location("wsl_hot_switch_under_test", HELPER_PATH)
switch = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(switch)
REAL_STAGE = switch.stage_token
REAL_COMMIT = switch.commit_token
REAL_RPC = switch.rpc
REAL_TERMINATE = switch.terminate_owned
EMAIL = "new@example.test"
PAYLOAD = json.dumps({
    "id_token_email": EMAIL,
    "token": {"access_token": "synthetic-offline-token"},
}).encode()
OLD_TOKEN = b"synthetic-old-token"
VERIFY_METHODS = ["HasAuthToken", "GetAuthStatus", "GetUserStatus"]


class FakeClock:
    """Advance waits deterministically, with a hard bound on runaway loops."""

    def __init__(self, on_sleep=None):
        self.now = 100.0
        self.calls = 0
        self.sleeps = []
        self.on_sleep = on_sleep

    def monotonic(self):
        self.calls += 1
        if self.calls > 500:
            raise AssertionError("unbounded monotonic polling")
        return self.now

    def sleep(self, duration):
        if len(self.sleeps) >= 200:
            raise AssertionError("unbounded sleep polling")
        self.sleeps.append(duration)
        self.now += duration
        if self.on_sleep is not None:
            self.on_sleep(duration)


@contextlib.contextmanager
def http_fixture(responder):
    """Serve only loopback; close the listener and join the thread even on failure."""
    requests = []
    errors = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            try:
                body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
                method = self.path.rsplit("/", 1)[-1]
                requests.append((self.path, body, self.headers.get("x-codeium-csrf-token"),
                                 self.headers.get("Content-Type")))
                status, value = responder(method)
                data = value if isinstance(value, bytes) else json.dumps(value).encode()
            except Exception as error:
                errors.append(error)
                status, data = 500, b"{}"
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_args):
            pass

    class BoundedHTTPServer(HTTPServer):
        def get_request(self):
            connection, address = super().get_request()
            connection.settimeout(2)
            return connection, address

    server = BoundedHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever,
                              kwargs={"poll_interval": 0.01}, daemon=True)
    thread.start()
    try:
        yield server.server_address[1], requests, errors
    finally:
        try:
            server.shutdown()
        finally:
            server.server_close()
            thread.join(timeout=3)
        if thread.is_alive():
            raise AssertionError("HTTP fixture thread did not stop")


class SynchronizeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="wsl-switch-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.home = self.root / "home"
        self.gemini = self.home / ".gemini"
        self.gemini.mkdir(parents=True, mode=0o700)
        self.target = self.gemini / "jetski-standalone-oauth-token"
        self.target.write_bytes(OLD_TOKEN)
        self.events = []
        self.protected = []
        backing = self.root / "protected"
        backing.mkdir()
        for name in ("oauth_creds.json", "google_accounts.json", "plugin-secrets"):
            destination = backing / name
            destination.write_bytes(b"unchanged synthetic companion data")
            link = self.gemini / name
            link.symlink_to(destination)
            self.protected.append((link, os.readlink(link), link.lstat().st_ino,
                                   destination, destination.read_bytes(),
                                   destination.stat().st_mtime_ns))

        self.patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=str(self.home)))
        self.snapshot = self.patch("process_snapshot", return_value=[])
        self.owned = self.patch("still_owned", return_value=True)
        self.listener = self.patch("owns_listener", return_value=True)
        self.rpc = self.patch("rpc", side_effect=AssertionError("unexpected RPC"))
        self.kill = self.patch("os.kill", side_effect=AssertionError("real signaling forbidden"))
        self.terminate = self.patch("terminate_owned", side_effect=self.record_termination)
        self.stage = self.patch("stage_token", side_effect=self.record_stage)
        self.commit = self.patch("commit_token", side_effect=self.record_commit)

    def patch(self, name, **kwargs):
        # The file is imported by path, without adding a package to sys.path.
        owner, attribute = switch, name
        if "." in name:
            owner_name, attribute = name.split(".", 1)
            owner = getattr(switch, owner_name)
        patcher = mock.patch.object(owner, attribute, **kwargs)
        result = patcher.start()
        self.addCleanup(patcher.stop)
        return result

    def tearDown(self):
        self.assert_no_staged_files()
        for link, raw_link, inode, destination, data, modified in self.protected:
            self.assertTrue(link.is_symlink())
            self.assertEqual(os.readlink(link), raw_link)
            self.assertEqual(link.lstat().st_ino, inode)
            self.assertEqual(destination.read_bytes(), data)
            self.assertEqual(destination.stat().st_mtime_ns, modified)
        self.kill.assert_not_called()

    def state(self):
        if not self.target.exists():
            return "absent"
        contents = self.target.read_bytes()
        return "old" if contents == OLD_TOKEN else "new" if contents == PAYLOAD else "other"

    def assert_no_staged_files(self):
        self.assertEqual(list(self.gemini.glob(".jetski-switch-*")), [])

    def assert_committed(self):
        self.assertEqual(self.target.read_bytes(), PAYLOAD)
        self.assertEqual(stat.S_IMODE(self.target.stat().st_mode), 0o600)
        self.assert_no_staged_files()

    def record_stage(self, gemini, payload):
        staged = REAL_STAGE(gemini, payload)
        self.assertEqual(staged.read_bytes(), payload)
        self.assertEqual(stat.S_IMODE(staged.stat().st_mode), 0o600)
        self.events.append(("stage", self.state()))
        return staged

    def record_commit(self, staged, target):
        self.events.append(("replace", self.state()))
        inode = staged.stat().st_ino
        REAL_COMMIT(staged, target)
        self.assertFalse(staged.exists())
        self.assertEqual(target.stat().st_ino, inode)
        self.events.append(("published", self.state()))

    def record_termination(self, home, processes, deadline):
        self.assertEqual(home, self.home)
        self.events.append(("terminate", tuple(p["pid"] for p in processes), self.state()))
        if self.snapshot.side_effect is None:
            stopped = {(p["pid"], p["start"]) for p in processes}
            self.snapshot.return_value = [p for p in self.snapshot.return_value
                                          if (p["pid"], p["start"]) not in stopped]

    def hub(self, pid=41001, hub_port=42001, http_port=43001):
        args = [str(self.gemini / "bin/agy"), "--hub", "--app_data_dir=antigravity",
                "--hub-port=" + str(hub_port)]
        process = {"pid": pid, "start": "123456", "args": args, "hub": True}
        directory = self.gemini / "antigravity/daemon"
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / ("hub_" + str(hub_port) + ".json")
        path.write_text(json.dumps({"pid": pid, "httpPort": http_port,
                                    "csrfToken": "synthetic-csrf"}))
        return process

    def successful_rpc(self, endpoint, method, deadline):
        self.events.append(("rpc", endpoint[0], method, self.state()))
        if method == "AuthLogout":
            self.target.unlink(missing_ok=True)
            self.events.append(("deleted", self.state()))
            return {}
        return {"HasAuthToken": {"hasAuthToken": True},
                "GetAuthStatus": {"valid": True},
                "GetUserStatus": {"userStatus": {"email": EMAIL.upper()}}}[method]

    def run_switch(self):
        return switch.synchronize(self.home, PAYLOAD, EMAIL)

    def test_hot_http_delayed_logout_preserves_pid_and_publishes_atomically(self):
        cancelled = threading.Event()
        workers = []

        def delete_later():
            if not cancelled.wait(0.12):
                self.target.unlink()
                self.events.append(("deleted", self.state()))

        def respond(method):
            self.events.append(("http", method, self.state()))
            if method == "AuthLogout":
                self.assertEqual(self.state(), "old")
                staged = list(self.gemini.glob(".jetski-switch-*"))
                self.assertEqual(len(staged), 1)
                self.assertEqual(stat.S_IMODE(staged[0].stat().st_mode), 0o600)
                worker = threading.Thread(target=delete_later, daemon=True)
                workers.append(worker)
                worker.start()
                return 200, {}
            self.assertEqual(self.state(), "new")
            return 200, {"HasAuthToken": {"hasAuthToken": True},
                         "GetAuthStatus": {"valid": True},
                         "GetUserStatus": {"userStatus": {"email": EMAIL.upper()}}}[method]

        try:
            with http_fixture(respond) as (port, requests, errors):
                process = self.hub(http_port=port)
                self.snapshot.return_value = [process]
                self.rpc.side_effect = REAL_RPC
                result = self.run_switch()
                self.assertEqual(result["method"], "hot")
                self.assertEqual(result["hubs"], 1)
                self.assertEqual(errors, [])
                self.assertEqual([r[0].rsplit("/", 1)[-1] for r in requests],
                                 ["AuthLogout"] + VERIFY_METHODS)
                for path, body, csrf, content_type in requests:
                    self.assertTrue(path.startswith(
                        "/exa.language_server_pb.LanguageServerService/"))
                    self.assertEqual(body, b"{}")
                    self.assertEqual(csrf, "synthetic-csrf")
                    self.assertEqual(content_type, "application/json")
        finally:
            cancelled.set()
            for worker in workers:
                worker.join(timeout=2)
                self.assertFalse(worker.is_alive())
        self.assertLess(self.events.index(("deleted", "absent")),
                        self.events.index(("replace", "absent")))
        self.assertEqual([event[2] for event in self.events if event[0] == "http"],
                         ["old", "new", "new", "new"])
        self.terminate.assert_not_called()
        self.assertTrue(all(call.args[0]["pid"] == process["pid"]
                            for call in self.owned.call_args_list))
        self.assert_committed()

    def test_no_hub_writes_token_without_signaling(self):
        result = self.run_switch()
        self.assertEqual(result, {"method": "written", "reason": "no_live_hub", "processes": 0})
        self.rpc.assert_not_called()
        self.assertEqual(self.terminate.call_args.args[1], [])
        self.assert_committed()

    def test_no_hub_restarts_only_discovered_legacy_targets_before_publish(self):
        legacy = {"pid": 41002, "start": "444", "hub": False,
                  "args": [str(self.home / ".antigravity-server/bin/language_server") ]}
        self.snapshot.return_value = [legacy]
        result = self.run_switch()
        self.assertEqual(result, {"method": "restart", "reason": "no_live_hub", "processes": 1})
        self.rpc.assert_not_called()
        self.assertEqual(self.events[:3], [("stage", "old"),
                                          ("terminate", (41002,), "old"), ("replace", "old")])
        self.assert_committed()

    def test_multiple_hubs_restart_before_commit_without_ambiguous_logout(self):
        self.snapshot.return_value = [self.hub(), self.hub(41002, 42002, 43002)]
        result = self.run_switch()
        self.assertEqual(result, {"method": "restart", "reason": "multiple_live_hubs",
                                  "processes": 2})
        self.rpc.assert_not_called()
        self.assertEqual(self.events, [("stage", "old"),
                                      ("terminate", (41001, 41002), "old"),
                                      ("replace", "old"), ("published", "new")])
        self.assert_committed()

    def verification_failure(self, overrides):
        self.snapshot.return_value = [self.hub()]
        clock = FakeClock()
        self.patch("time", new=clock)

        def respond(endpoint, method, deadline):
            value = self.successful_rpc(endpoint, method, deadline)
            return overrides.get(method, value)

        self.rpc.side_effect = respond
        result = self.run_switch()
        self.assertEqual(result, {"method": "restart", "reason": "account_verification_failed",
                                  "processes": 1})
        self.assertLess(clock.now, 110.2)
        self.assertGreaterEqual(len(clock.sleeps), 1)
        self.assertEqual(self.stage.call_count, 2)
        self.assertEqual(self.commit.call_count, 2)
        self.assertLess(self.events.index(("terminate", (41001,), "new")),
                        len(self.events) - 2)
        self.assertEqual(self.events[-2:], [("replace", "new"), ("published", "new")])
        self.assert_committed()

    def test_wrong_live_email_cannot_be_masked_by_matching_id_token_email(self):
        self.verification_failure({"GetUserStatus": {
            "id_token_email": EMAIL, "userStatus": {"email": "old@example.test"}}})

    def test_invalid_auth_status_falls_back_even_with_matching_live_email(self):
        self.verification_failure({"GetAuthStatus": {"valid": False}})

    def test_missing_auth_token_falls_back_even_with_valid_matching_account(self):
        self.verification_failure({"HasAuthToken": {"hasAuthToken": False}})

    def test_truthy_non_boolean_status_is_not_success(self):
        self.verification_failure({"HasAuthToken": {"hasAuthToken": "true"},
                                   "GetAuthStatus": {"valid": 1}})

    def test_missing_live_user_status_is_not_success(self):
        self.verification_failure({"GetUserStatus": {"id_token_email": EMAIL}})

    def test_rpc_errors_at_each_hot_step_fall_back_before_republishing(self):
        process = self.hub()
        self.snapshot.return_value = [process]
        for failing_method in ["AuthLogout"] + VERIFY_METHODS:
            with self.subTest(method=failing_method):
                self.snapshot.return_value = [process]
                self.target.write_bytes(OLD_TOKEN)
                self.events.clear()

                def respond(endpoint, method, deadline):
                    if method == failing_method:
                        self.events.append(("rpc_failed", method, self.state()))
                        raise switch.SwitchError("rpc_failed_" + method)
                    return self.successful_rpc(endpoint, method, deadline)

                self.rpc.side_effect = respond
                result = self.run_switch()
                self.assertEqual(result, {"method": "restart", "processes": 1,
                                          "reason": "rpc_failed_" + failing_method})
                termination = next(i for i, event in enumerate(self.events)
                                   if event[0] == "terminate")
                final_replace = max(i for i, event in enumerate(self.events)
                                    if event[0] == "replace")
                self.assertLess(termination, final_replace)
                self.assert_committed()

    def test_logout_deletion_timeout_terminates_before_only_commit(self):
        process = self.hub()
        self.snapshot.return_value = [process]
        clock = FakeClock()
        self.patch("time", new=clock)

        def logout(endpoint, method, deadline):
            self.assertEqual(method, "AuthLogout")
            self.assertEqual(self.state(), "old")
            return {}

        self.rpc.side_effect = logout
        self.assertEqual(self.run_switch(), {"method": "restart", "processes": 1,
                                            "reason": "logout_delete_timeout"})
        self.assertEqual(self.commit.call_count, 1)
        self.assertEqual(self.events, [("stage", "old"),
                                      ("terminate", (41001,), "old"),
                                      ("replace", "old"), ("published", "new")])
        self.assertLess(clock.now, 102.2)
        self.assert_committed()

    def test_stale_and_invalid_metadata_skip_logout_and_restart(self):
        process = self.hub()
        self.snapshot.return_value = [process]
        path = self.gemini / "antigravity/daemon/hub_42001.json"
        for metadata in ({"pid": 99999, "httpPort": 43001, "csrfToken": "synthetic"},
                         {"pid": 41001, "httpPort": "43001", "csrfToken": "synthetic"},
                         "invalid-json", None):
            with self.subTest(metadata_kind=type(metadata).__name__):
                self.snapshot.return_value = [process]
                self.target.write_bytes(OLD_TOKEN)
                self.events.clear()
                if metadata is None:
                    path.unlink(missing_ok=True)
                else:
                    path.write_text(metadata if isinstance(metadata, str) else json.dumps(metadata))
                result = self.run_switch()
                self.assertEqual(result["method"], "restart")
                self.assertIn(result["reason"], ("hub_metadata_invalid", "hub_metadata_unavailable"))
                self.rpc.assert_not_called()
                self.assertEqual(self.events[1], ("terminate", (41001,), "old"))
                self.assert_committed()

    def test_unowned_listener_metadata_cannot_trigger_logout(self):
        self.snapshot.return_value = [self.hub()]
        self.listener.return_value = False
        result = self.run_switch()
        self.assertEqual(result["reason"], "hub_metadata_invalid")
        self.assertEqual(result["method"], "restart")
        self.rpc.assert_not_called()
        self.assert_committed()

    def test_pid_change_between_discovery_and_logout_uses_fresh_snapshot(self):
        process = self.hub()
        legacy = {"pid": 41003, "start": "555", "args": [], "hub": False}
        self.snapshot.side_effect = [[process], [legacy], []]
        self.owned.side_effect = [True, False]
        result = self.run_switch()
        self.assertEqual(result, {"method": "restart", "reason": "hub_changed", "processes": 1})
        self.rpc.assert_not_called()
        self.assertEqual(self.terminate.call_args.args[1], [legacy])
        self.assert_committed()

    def test_pid_change_after_commit_cannot_report_hot_success(self):
        self.snapshot.return_value = [self.hub()]
        self.owned.side_effect = [True, True, False]
        self.rpc.side_effect = self.successful_rpc
        self.assertEqual(self.run_switch()["reason"], "hub_changed")
        self.assertEqual([call.args[1] for call in self.rpc.call_args_list], ["AuthLogout"])
        self.assertEqual(self.commit.call_count, 2)
        self.terminate.assert_called_once()
        self.assert_committed()

    def test_multiple_hubs_failed_restart_never_publishes_or_claims_partial_success(self):
        self.snapshot.return_value = [self.hub(), self.hub(41002, 42002, 43002)]
        self.terminate.side_effect = switch.SwitchError("restart_timeout")
        with self.assertRaisesRegex(switch.SwitchError, "^restart_timeout$"):
            self.run_switch()
        self.rpc.assert_not_called()
        self.commit.assert_not_called()
        self.assertEqual(self.state(), "old")
        self.assert_no_staged_files()

    def test_initially_absent_token_restarts_without_issuing_logout(self):
        self.snapshot.return_value = [self.hub()]
        self.target.unlink()
        result = self.run_switch()
        self.assertEqual(result, {"method": "restart", "reason": "logout_without_existing_token",
                                  "processes": 1})
        self.rpc.assert_not_called()
        self.assertEqual(self.events, [("stage", "absent"), ("terminate", (41001,), "absent"),
                                      ("replace", "absent"), ("published", "new")])
        self.assert_committed()

    def test_respawn_before_fallback_commit_fails_without_publishing(self):
        original = self.hub()
        replacement = dict(original, pid=41009, start="replacement")
        self.snapshot.side_effect = [[original], [original], [replacement]]
        self.rpc.side_effect = switch.SwitchError("rpc_failed_AuthLogout")
        with self.assertRaisesRegex(switch.SwitchError, "^process_respawned_before_commit$"):
            self.run_switch()
        self.assertEqual(self.terminate.call_args.args[1], [original])
        self.commit.assert_not_called()
        self.assertEqual(self.state(), "old")
        self.assert_no_staged_files()

    def test_file_staging_fsync_failure_cleans_up_without_logout_or_signal(self):
        self.snapshot.return_value = [self.hub()]
        self.patch("os.fsync", side_effect=OSError("synthetic disk failure"))
        with self.assertRaises(OSError):
            self.run_switch()
        self.assertEqual(self.state(), "old")
        self.snapshot.assert_not_called()
        self.rpc.assert_not_called()
        self.terminate.assert_not_called()
        self.commit.assert_not_called()
        self.assert_no_staged_files()

    def test_mkstemp_failure_has_no_logout_or_termination(self):
        self.patch("tempfile.mkstemp", side_effect=OSError("synthetic staging failure"))
        with self.assertRaises(OSError):
            self.run_switch()
        self.assertEqual(self.state(), "old")
        self.rpc.assert_not_called()
        self.terminate.assert_not_called()
        self.commit.assert_not_called()

    def test_restart_failure_does_not_commit_or_return_success_and_releases_lock(self):
        self.snapshot.return_value = [self.hub()]
        self.rpc.side_effect = switch.SwitchError("rpc_failed_AuthLogout")
        self.terminate.side_effect = switch.SwitchError("restart_timeout")
        with self.assertRaisesRegex(switch.SwitchError, "^restart_timeout$"):
            self.run_switch()
        self.assertEqual(self.state(), "old")
        self.commit.assert_not_called()
        self.assert_no_staged_files()
        self.snapshot.return_value = []
        self.terminate.side_effect = self.record_termination
        self.assertEqual(self.run_switch()["method"], "written")
        self.assert_committed()

    def test_atomic_replace_failure_cleans_stage_without_claiming_success(self):
        self.patch("os.replace", side_effect=OSError("synthetic replace failure"))
        with self.assertRaises(OSError):
            self.run_switch()
        self.assertEqual(self.state(), "old")
        self.assert_no_staged_files()

    def test_rejected_home_ownership_has_no_filesystem_or_process_side_effects(self):
        self.patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=str(self.root)))
        before = set(self.gemini.iterdir())
        with self.assertRaisesRegex(switch.SwitchError, "^home_owner_mismatch$"):
            self.run_switch()
        self.assertEqual(set(self.gemini.iterdir()), before)
        self.stage.assert_not_called()
        self.snapshot.assert_not_called()
        self.terminate.assert_not_called()
        self.rpc.assert_not_called()
        self.assertEqual(self.state(), "old")

    def test_invalid_payload_rejected_before_staging(self):
        for payload in (json.dumps({"id_token_email": "other@example.test",
                                    "token": {"access_token": "synthetic"}}).encode(),
                        json.dumps({"id_token_email": EMAIL,
                                    "token": {"access_token": ""}}).encode()):
            with self.subTest(payload_kind="mismatch or empty"):
                with self.assertRaisesRegex(switch.SwitchError, "^invalid_payload$"):
                    switch.synchronize(self.home, payload, EMAIL)
        self.stage.assert_not_called()
        self.rpc.assert_not_called()
        self.terminate.assert_not_called()
        self.assertEqual(self.state(), "old")

    def test_symlinked_credential_directory_is_rejected(self):
        destination = self.root / "real-gemini"
        self.gemini.rename(destination)
        self.gemini.symlink_to(destination, target_is_directory=True)
        with self.assertRaisesRegex(switch.SwitchError, "^credential_directory_invalid$"):
            self.run_switch()
        self.stage.assert_not_called()
        self.rpc.assert_not_called()
        self.terminate.assert_not_called()
        self.assertEqual(self.state(), "old")

    def test_busy_real_flock_times_out_without_staging_and_is_reusable(self):
        lock_path = self.gemini / ".antigravity-tools-wsl-sync.lock"
        fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
        clock = FakeClock()
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with mock.patch.object(switch, "time", clock):
                with self.assertRaisesRegex(switch.SwitchError, "^sync_busy$"):
                    self.run_switch()
            self.assertLess(clock.now, 102.2)
            self.stage.assert_not_called()
            self.rpc.assert_not_called()
            self.terminate.assert_not_called()
            self.assertEqual(self.state(), "old")
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
            os.close(fd)
        self.assertEqual(self.run_switch()["method"], "written")
        self.assert_committed()


class ProcAndMetadataTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="wsl-proc-test-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.home = self.root / "home"
        self.home.mkdir()
        self.proc = self.root / "proc"
        self.proc.mkdir()

        def fixture_path(*parts):
            path = Path(*parts)
            if path == Path("/proc") or Path("/proc") in path.parents:
                return self.proc / path.relative_to("/proc")
            return path

        patcher = mock.patch.object(switch, "Path", side_effect=fixture_path)
        patcher.start()
        self.addCleanup(patcher.stop)
        safety = mock.patch.object(switch.os, "kill", side_effect=AssertionError("real kill forbidden"))
        safety.start()
        self.addCleanup(safety.stop)

    def process(self, pid, relative, extra=(), start="98765", home=None):
        executable = (self.home if home is None else home) / relative
        args = [str(executable)] + list(extra)
        directory = self.proc / str(pid)
        directory.mkdir(exist_ok=True)
        (directory / "cmdline").write_bytes(("\0".join(args) + "\0").encode())
        self.write_start(pid, start)
        return {"pid": pid, "start": start, "args": args,
                "hub": relative == ".gemini/bin/agy" and "--hub" in extra}

    def write_start(self, pid, start):
        fields = ["S"] + ["0"] * 18 + [start] + ["0"] * 4
        (self.proc / str(pid) / "stat").write_text(
            str(pid) + " (worker (name with spaces)) " + " ".join(fields))

    def live_hub(self, pid=51001, hub_port=52001, http_port=53001):
        process = self.process(pid, ".gemini/bin/agy",
                               ["--hub", "--app_data_dir=antigravity", "--hub-port=" + str(hub_port)])
        directory = self.home / ".gemini/antigravity/daemon"
        directory.mkdir(parents=True, exist_ok=True)
        metadata = directory / ("hub_" + str(hub_port) + ".json")
        metadata.write_text(json.dumps({"pid": pid, "httpPort": http_port,
                                        "csrfToken": "synthetic-metadata-csrf"}))
        self.socket_fixture(pid, http_port)
        return process, metadata

    def socket_fixture(self, pid, port, address="0100007F", state="0A", inode="7821"):
        fds = self.proc / str(pid) / "fd"
        fds.mkdir(exist_ok=True)
        socket = fds / "3"
        socket.unlink(missing_ok=True)
        socket.symlink_to("socket:[7821]")
        (self.proc / "net").mkdir(exist_ok=True)
        (self.proc / "net/tcp").write_text(
            "sl local_address rem_address st tx_queue rx_queue inode\n"
            + f"0: {address}:{port:04X} 00000000:0000 {state} "
            + f"00000000:00000000 00:00000000 00000000 0 0 {inode}\n")

    def test_process_snapshot_finds_only_owned_hubs_and_legacy_targets(self):
        expected = [
            self.process(51001, ".gemini/bin/agy", ["--hub", "--app_data_dir=antigravity"]),
            self.process(51002, ".gemini/bin/agy", ["--hub", "--app_data_dir", "antigravity"]),
            self.process(51003, ".antigravity-server/bin/language_server_linux"),
            self.process(51004, ".config/Antigravity/bin/language_server"),
            self.process(51005, ".config/Antigravity IDE/bin/agy"),
            self.process(51006, ".vscode-server/extensions/Google.GeminiCodeAssist/bin/language_server"),
        ]
        self.process(51010, ".gemini/bin/agy", ["--hub", "--app_data_dir=unrelated"])
        self.process(51011, ".gemini/bin/agy", ["--app_data_dir=antigravity"])
        self.process(51012, ".gemini/bin/agy-other", ["--hub", "--app_data_dir=antigravity"])
        self.process(51013, ".vscode-server/unrelated/language_server")
        self.process(51014, ".antigravity-server/bin/unrelated")
        self.process(51015, ".gemini/bin/agy", ["--hub", "--app_data_dir=antigravity"],
                     home=self.root / "home-other")
        self.process(51016, ".gemini/bin/agy", ["--hub", "--app_data_dir=antigravity"])
        foreign = self.proc / "51016"
        real_stat = Path.stat

        def file_stat(path, *args, **kwargs):
            if path == foreign:
                return SimpleNamespace(st_uid=os.getuid() + 1)
            return real_stat(path, *args, **kwargs)

        with mock.patch.object(Path, "stat", autospec=True, side_effect=file_stat):
            found = switch.process_snapshot(self.home)
        self.assertEqual(sorted(found, key=lambda p: p["pid"]), expected)

    def test_process_snapshot_ignores_malformed_and_vanished_proc_entries(self):
        valid = self.process(51001, ".gemini/bin/agy", ["--hub", "--app_data_dir=antigravity"])
        for pid, contents in ((51002, b""), (51003, b"\xff\0")):
            directory = self.proc / str(pid)
            directory.mkdir()
            (directory / "cmdline").write_bytes(contents)
        self.process(51004, ".gemini/bin/agy", ["--hub", "--app_data_dir=antigravity"])
        (self.proc / "51004/stat").write_text("invalid stat")
        (self.proc / "51005").mkdir()
        (self.proc / "not-a-pid").mkdir()
        self.assertEqual(switch.process_snapshot(self.home), [valid])

    def test_still_owned_requires_the_same_pid_and_start_time(self):
        process = self.process(51001, ".gemini/bin/agy", ["--hub", "--app_data_dir=antigravity"])
        self.assertTrue(switch.still_owned(process, self.home))
        self.write_start(51001, "98766")
        self.assertFalse(switch.still_owned(process, self.home))
        process["pid"] = 51999
        self.assertFalse(switch.still_owned(process, self.home))

    def test_metadata_matches_live_owned_socket_and_returns_only_endpoint(self):
        process, metadata = self.live_hub()
        value = json.loads(metadata.read_text())
        value["oauthCredentials"] = {"access_token": "synthetic-never-returned"}
        metadata.write_text(json.dumps(value))
        self.assertEqual(switch.hub_endpoint(self.home, process),
                         (53001, "synthetic-metadata-csrf"))
        process["args"][-1:] = ["--hub-port", "52001"]
        self.assertEqual(switch.hub_endpoint(self.home, process)[0], 53001)
        value.pop("pid")
        metadata.write_text(json.dumps(value))
        self.assertEqual(switch.hub_endpoint(self.home, process)[0], 53001)

    def test_listener_requires_loopback_listening_port_and_owned_inode(self):
        process, _ = self.live_hub()
        self.assertTrue(switch.owns_listener(process["pid"], 53001))
        for changes in ({"address": "00000000"}, {"state": "01"},
                        {"inode": "9999"}, {"port": 53002}):
            with self.subTest(changes=changes):
                arguments = {"pid": process["pid"], "port": 53001}
                arguments.update(changes)
                self.socket_fixture(**arguments)
                self.assertFalse(switch.owns_listener(process["pid"], 53001))

    def test_missing_or_malformed_listener_table_is_not_owned(self):
        process, _ = self.live_hub()
        tcp = self.proc / "net/tcp"
        tcp.write_text("header\nmalformed\n")
        self.assertFalse(switch.owns_listener(process["pid"], 53001))
        tcp.unlink()
        self.assertFalse(switch.owns_listener(process["pid"], 53001))

    def test_invalid_metadata_is_rejected_without_disclosing_credentials(self):
        process, metadata = self.live_hub()
        baseline = {"pid": 51001, "httpPort": 53001, "csrfToken": "synthetic-secret-marker"}
        invalid = [{"pid": 51002}, {"httpPort": True}, {"httpPort": "53001"},
                   {"httpPort": 0}, {"httpPort": 65536}, {"csrfToken": ""},
                   {"csrfToken": 123}, {"csrfToken": "synthetic-secret-marker\n"},
                   {"csrfToken": "non-ascii-\u00e9"}, {"csrfToken": "x" * 4097}]
        for changes in invalid:
            with self.subTest(field=next(iter(changes))):
                metadata.write_text(json.dumps(dict(baseline, **changes)))
                with self.assertRaises(switch.SwitchError) as raised:
                    switch.hub_endpoint(self.home, process)
                self.assertEqual(str(raised.exception), "hub_metadata_invalid")
                self.assertNotIn("synthetic-secret-marker", str(raised.exception))

    def test_metadata_rejects_reused_pid_even_when_socket_still_matches(self):
        process, _ = self.live_hub()
        self.write_start(process["pid"], "98766")
        with self.assertRaisesRegex(switch.SwitchError, "^hub_metadata_invalid$"):
            switch.hub_endpoint(self.home, process)

    def test_metadata_invalid_owner_type_size_and_missing_json(self):
        process, metadata = self.live_hub()
        info = metadata.stat()
        for mode, uid in ((info.st_mode, os.getuid() + 1), (stat.S_IFDIR | 0o700, os.getuid())):
            with self.subTest(kind="owner or type"):
                with mock.patch.object(switch.os, "fstat", return_value=SimpleNamespace(
                        st_mode=mode, st_uid=uid, st_size=info.st_size)):
                    with self.assertRaisesRegex(switch.SwitchError, "^hub_metadata_invalid$"):
                        switch.hub_endpoint(self.home, process)
        metadata.write_bytes(b"x" * 65537)
        with self.assertRaisesRegex(switch.SwitchError, "^hub_metadata_invalid$"):
            switch.hub_endpoint(self.home, process)
        metadata.write_text("not-json")
        with self.assertRaisesRegex(switch.SwitchError, "^hub_metadata_unavailable$"):
            switch.hub_endpoint(self.home, process)
        metadata.unlink()
        with self.assertRaisesRegex(switch.SwitchError, "^hub_metadata_unavailable$"):
            switch.hub_endpoint(self.home, process)

    def test_invalid_hub_port_does_not_read_metadata_or_disclose_credentials(self):
        process, _ = self.live_hub()
        for flag in ([], ["--hub-port"], ["--hub-port=0"], ["--hub-port=65536"],
                     ["--hub-port=not-a-port"]):
            with self.subTest(flag=flag):
                process["args"] = process["args"][:3] + flag
                with self.assertRaisesRegex(switch.SwitchError, "^hub_metadata_unavailable$"):
                    switch.hub_endpoint(self.home, process)


class TerminateOwnedTests(unittest.TestCase):
    def setUp(self):
        self.home = Path("/synthetic-home-unused")
        self.owned = {"pid": 61001, "start": "100", "args": [], "hub": True}
        self.reused = {"pid": 61002, "start": "200", "args": [], "hub": False}
        patcher = mock.patch.object(switch.os, "kill")
        self.kill = patcher.start()
        self.addCleanup(patcher.stop)

    def test_terminate_signals_only_still_owned_processes_then_waits(self):
        with mock.patch.object(switch, "still_owned", side_effect=[True, False, False, False]):
            REAL_TERMINATE(self.home, [self.owned, self.reused], switch.time.monotonic() + 1)
        self.kill.assert_called_once_with(61001, signal.SIGTERM)

    def test_reused_pid_is_never_signaled_even_if_new_process_is_owned(self):
        replacement = dict(self.owned, start="101")
        with mock.patch.object(switch, "process_snapshot", return_value=[replacement]):
            REAL_TERMINATE(self.home, [self.owned], switch.time.monotonic() + 1)
        self.kill.assert_not_called()

    def test_termination_wait_is_bounded_and_timeout_is_not_success(self):
        clock = FakeClock()
        with mock.patch.object(switch, "time", clock), \
                mock.patch.object(switch, "still_owned", return_value=True):
            with self.assertRaisesRegex(switch.SwitchError, "^restart_timeout$"):
                REAL_TERMINATE(self.home, [self.owned], clock.monotonic() + 0.12)
        self.kill.assert_called_once_with(61001, signal.SIGTERM)
        self.assertLessEqual(len(clock.sleeps), 3)

    def test_signal_failure_is_propagated_without_success(self):
        self.kill.side_effect = OSError("synthetic signal failure")
        with mock.patch.object(switch, "still_owned", return_value=True):
            with self.assertRaises(OSError):
                REAL_TERMINATE(self.home, [self.owned], switch.time.monotonic() + 1)


class RpcTests(unittest.TestCase):
    def test_actual_rpc_posts_empty_json_with_csrf_to_loopback(self):
        with http_fixture(lambda method: (200, {"valid": True})) as (port, requests, errors):
            result = REAL_RPC((port, "synthetic-csrf"), "GetAuthStatus", switch.time.monotonic() + 2)
            self.assertEqual(result, {"valid": True})
            self.assertEqual(errors, [])
            self.assertEqual(requests, [(
                "/exa.language_server_pb.LanguageServerService/GetAuthStatus", b"{}",
                "synthetic-csrf", "application/json")])

    def test_actual_rpc_rejects_http_json_shape_and_oversized_errors(self):
        for status, value, reason in (
                (503, {}, "rpc_failed_GetAuthStatus"),
                (200, b"not-json", "rpc_failed_GetAuthStatus"),
                (200, [], "rpc_invalid_GetAuthStatus"),
                (200, b"x" * 1048577, "rpc_failed_GetAuthStatus")):
            with self.subTest(status=status, kind=type(value).__name__, size=len(value)):
                with http_fixture(lambda method: (status, value)) as (port, _requests, errors):
                    with self.assertRaises(switch.SwitchError) as raised:
                        REAL_RPC((port, "synthetic-csrf"), "GetAuthStatus",
                                 switch.time.monotonic() + 2)
                    self.assertEqual(str(raised.exception), reason)
                    self.assertNotIn("synthetic-csrf", str(raised.exception))
                    self.assertEqual(errors, [])

    def test_expired_rpc_deadline_does_not_open_a_connection(self):
        clock = FakeClock()
        with mock.patch.object(switch, "time", clock), \
                mock.patch.object(switch.http.client, "HTTPConnection") as connection:
            with self.assertRaisesRegex(switch.SwitchError, "^rpc_timeout$"):
                REAL_RPC((1, "synthetic-csrf"), "AuthLogout", clock.monotonic())
        connection.assert_not_called()

    def test_rpc_connection_failure_is_sanitized_and_connection_closed(self):
        connection = mock.Mock()
        connection.request.side_effect = OSError("synthetic-csrf must not leak")
        with mock.patch.object(switch.http.client, "HTTPConnection", return_value=connection):
            with self.assertRaisesRegex(switch.SwitchError, "^rpc_failed_AuthLogout$"):
                REAL_RPC((1, "synthetic-csrf"), "AuthLogout", switch.time.monotonic() + 2)
        connection.close.assert_called_once_with()


if __name__ == "__main__":
    unittest.main(testRunner=unittest.TextTestRunner(stream=sys.stdout, verbosity=2))
