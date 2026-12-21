#!/usr/bin/env python3
"""Offline tests for placement-apply-transfers.py and placement-record-ids.py (loopback only)."""
import contextlib
import copy
import http.server
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.parse

HERE = Path(__file__).resolve().parent
APPLY_SCRIPT = HERE / "placement-apply-transfers.py"
RECORD_SCRIPT = HERE / "placement-record-ids.py"

spec = importlib.util.spec_from_file_location("apply_transfers", APPLY_SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

GL_TOKEN = (
    "synthetic-"
    "gitlab-"
    "token"
)
BB_TOKEN = (
    "synthetic-"
    "bitbucket-"
    "token"
)


def clean_env(extra=None):
    env = dict(os.environ)
    for key in ("PLACEMENT_FILE", "GITLAB_API_BASE", "BITBUCKET_API_BASE", "CFRG_GITLAB_TOKEN", "CFRG_BITBUCKET_TOKEN"):
        env.pop(key, None)
    if extra:
        env.update(extra)
    return env


def run_script(script, args, env_extra=None, stdin_text=None):
    return subprocess.run(
        [sys.executable, str(script), *args],
        capture_output=True,
        text=True,
        env=clean_env(env_extra),
        input=stdin_text,
        timeout=30,
    )


def dest(provider, path, repository_id, namespace):
    return {"provider": provider, "path": path, "namespace": namespace, "repository_id": repository_id}


def document():
    return {
        "native": {
            "repositories": [
                {
                    "path": "org-a/app",
                    "destinations": [
                        dest("bitbucket", "org-b/app", "{old}", "CORE"),
                        dest("gitlab", "org-b/app", "42", "7"),
                        dest("github", "org-b/app", "5", "org-b"),
                    ],
                },
                {"path": "other/x", "destinations": [dest("bitbucket", "other/x", "{other}", "CORE")]},
            ]
        }
    }


def row(provider, old, new, destination="org-a/app"):
    return {
        "source": "org-a/app",
        "destination": destination,
        "state": "transferred",
        "provider": provider,
        "old_repository_id": old,
        "detail": {"repository_id": new},
    }


class Apply(unittest.TestCase):
    def test_bitbucket_gets_the_new_uuid_and_path(self):
        doc = document()
        messages, errors = mod.apply(doc, [row("bitbucket", "{old}", "{new}")])
        self.assertEqual(errors, [])
        d = doc["native"]["repositories"][0]["destinations"][0]
        self.assertEqual((d["repository_id"], d["path"], d["namespace"]), ("{new}", "org-a/app", "CORE"))
        self.assertEqual(len(messages), 1)

    def test_it_is_idempotent(self):
        doc = document()
        mod.apply(doc, [row("bitbucket", "{old}", "{new}")])
        again = copy.deepcopy(doc)
        messages, errors = mod.apply(again, [row("bitbucket", "{old}", "{new}")])
        self.assertEqual((messages, errors), ([], []))
        self.assertEqual(again, doc)

    def test_github_names_its_new_owner_as_namespace(self):
        doc = document()
        mod.apply(doc, [row("github", "5", "5")])
        d = doc["native"]["repositories"][0]["destinations"][2]
        self.assertEqual((d["path"], d["namespace"]), ("org-a/app", "org-a"))

    def test_gitlab_keeps_its_id_and_asks_for_the_group_id_to_be_recorded(self):
        doc = document()
        messages, _ = mod.apply(doc, [row("gitlab", "42", "42")])
        d = doc["native"]["repositories"][0]["destinations"][1]
        self.assertEqual((d["repository_id"], d["path"], d["namespace"]), ("42", "org-a/app", "7"))
        self.assertTrue(any("placement-record-ids.py" in m for m in messages))

    def test_the_provider_decides_between_equal_ids(self):
        doc = document()
        doc["native"]["repositories"][0]["destinations"][2]["repository_id"] = "42"
        _, errors = mod.apply(doc, [row("gitlab", "42", "42")])
        self.assertEqual(errors, [])
        self.assertEqual(doc["native"]["repositories"][0]["destinations"][2]["path"], "org-b/app")

    def test_no_match_and_incomplete_rows_are_errors(self):
        doc = document()
        _, errors = mod.apply(doc, [row("bitbucket", "{nobody}", "{new}")])
        self.assertEqual(len(errors), 1)
        bad = row("bitbucket", "{old}", "{new}")
        del bad["provider"]
        _, errors = mod.apply(doc, [bad])
        self.assertIn("incomplete", errors[0])

    def test_a_log_with_noise_and_both_report_shapes_are_read(self):
        r = row("bitbucket", "{old}", "{new}")
        noise = "warning: something\n" + json.dumps({"event": "native-response"}) + "\n" + json.dumps(r) + "\nnot json {\n"
        self.assertEqual(mod.rows_of(noise), [r])
        self.assertEqual(mod.rows_of(json.dumps({"complete": False, "repositories": [r, {"state": "configured"}]})), [r])
        self.assertEqual(mod.rows_of(json.dumps([r])), [r])
        self.assertEqual(mod.rows_of("nothing here"), [])


class Cli(unittest.TestCase):
    def run_cli(self, placement, report, *flags):
        argv = ["placement-apply-transfers", "--placement", str(placement), *flags, str(report)]
        old = sys.argv
        sys.argv = argv
        out, err = io.StringIO(), io.StringIO()
        code = 0
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                mod.main()
        except SystemExit as exit:
            code = exit.code or 0
        finally:
            sys.argv = old
        return code, out.getvalue(), err.getvalue()

    def test_check_writes_nothing_and_apply_writes_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement, report = Path(tmp, "placement.json"), Path(tmp, "report.json")
            placement.write_text(json.dumps(document(), indent=2) + "\n")
            report.write_text(json.dumps({"repositories": [row("bitbucket", "{old}", "{new}")]}))
            before = placement.read_text()
            self.assertEqual(self.run_cli(placement, report, "--check")[0], 1)
            self.assertEqual(placement.read_text(), before)
            self.assertEqual(self.run_cli(placement, report)[0], 0)
            self.assertIn("{new}", placement.read_text())
            self.assertEqual(self.run_cli(placement, report, "--check")[0], 0)

    def test_an_unmatched_row_writes_nothing_and_exits_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement, report = Path(tmp, "placement.json"), Path(tmp, "report.json")
            placement.write_text(json.dumps(document(), indent=2) + "\n")
            before = placement.read_text()
            report.write_text(json.dumps([row("bitbucket", "{old}", "{new}"), row("bitbucket", "{ghost}", "{x}")]))
            self.assertEqual(self.run_cli(placement, report)[0], 2)
            self.assertEqual(placement.read_text(), before)

    def test_a_synthetic_placement_is_untouched_by_a_report_without_moves(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement, report = Path(tmp, "placement.json"), Path(tmp, "report.json")
            placement.write_text(json.dumps(document(), indent=2) + "\n")
            before = placement.read_text()
            report.write_text(json.dumps({"repositories": [{"state": "configured"}]}))
            self.assertEqual(self.run_cli(placement, report, "--check")[0], 0)
            self.assertEqual(placement.read_text(), before)
            self.assertEqual(self.run_cli(placement, report)[0], 0)
            self.assertEqual(placement.read_text(), before)

    def test_missing_placement_exits_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp, "report.json")
            report.write_text(json.dumps({"repositories": []}))
            result = run_script(APPLY_SCRIPT, [str(report)])
            self.assertEqual(result.returncode, 2)
            self.assertIn("PLACEMENT_FILE", result.stderr)

    def test_placement_file_env_var_is_the_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement, report = Path(tmp, "placement.json"), Path(tmp, "report.json")
            placement.write_text(json.dumps(document(), indent=2) + "\n")
            report.write_text(json.dumps({"repositories": [row("bitbucket", "{old}", "{new}")]}))
            result = run_script(APPLY_SCRIPT, [str(report)], {"PLACEMENT_FILE": str(placement)})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("{new}", placement.read_text())


REQUESTS = []


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        REQUESTS.append((self.path, dict(self.headers)))
        if self.path.startswith("/projects/"):
            quoted = self.path[len("/projects/"):]
            path = urllib.parse.unquote(quoted)
            if path == "org-b/app":
                self._send(200, {"id": 123, "namespace": {"id": 456}})
            else:
                self._send(404, {"message": "404 Project Not Found"})
        elif self.path.startswith("/repositories/"):
            path = self.path[len("/repositories/"):]
            if path == "org-b/app":
                self._send(200, {"uuid": "{live-uuid}", "project": {"key": "LIVE"}})
            elif path == "org-b/noproject":
                self._send(200, {"uuid": "{np-uuid}"})
            else:
                self._send(404, {"error": {"message": "not found"}})
        else:
            self._send(404, {})

    def _send(self, code, payload):
        body = json.dumps(payload).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def record_document():
    absent_gl = dest("gitlab", "org-b/absent-gl", "9", "9")
    absent_gl["absent"] = True
    absent_bb = dest("bitbucket", "org-b/absent-bb", "{absent}", "CORE")
    absent_bb["absent"] = True
    return {
        "native": {
            "repositories": [
                {
                    "path": "org-a/app",
                    "destinations": [
                        dest("gitlab", "org-b/app", "1", "2"),
                        dest("bitbucket", "org-b/app", "{stale}", "OLD"),
                        dest("github", "org-b/app", "5", "org-b"),
                        absent_gl,
                        absent_bb,
                    ],
                },
                {
                    "path": "org-a/moved",
                    "destinations": [
                        dest("bitbucket", "org-b/moved", "{gone}", "CORE"),
                        dest("gitlab", "org-b/missing-gl", "77", "88"),
                        dest("bitbucket", "org-b/noproject", "{np-old}", "KEEP"),
                    ],
                },
            ]
        }
    }


class RecordIds(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        cls.port = cls.server.server_address[1]
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def setUp(self):
        REQUESTS.clear()

    def env(self, **extra):
        values = {
            "GITLAB_API_BASE": f"http://127.0.0.1:{self.port}",
            "BITBUCKET_API_BASE": f"http://127.0.0.1:{self.port}/",
            "CFRG_GITLAB_TOKEN": GL_TOKEN,
            "CFRG_BITBUCKET_TOKEN": BB_TOKEN,
        }
        values.update(extra)
        return values

    def write_placement(self, tmp, doc=None):
        placement = Path(tmp, "placement.json")
        placement.write_text(json.dumps(doc or record_document(), indent=2) + "\n")
        return placement

    def run_record(self, placement, *flags, env_extra=None):
        return run_script(RECORD_SCRIPT, ["--placement", str(placement), *flags], env_extra or self.env())

    def test_gitlab_and_bitbucket_are_recorded(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement = self.write_placement(tmp)
            result = self.run_record(placement)
            self.assertEqual(result.returncode, 0, result.stderr)
            doc = json.loads(placement.read_text())
            dests = doc["native"]["repositories"][0]["destinations"]
            self.assertEqual((dests[0]["repository_id"], dests[0]["namespace"]), ("123", "456"))
            self.assertEqual((dests[1]["repository_id"], dests[1]["namespace"]), ("{live-uuid}", "LIVE"))
            self.assertIn("gitlab org-b/app: 1/2 -> 123/456", result.stdout)
            self.assertIn("bitbucket org-b/app: {stale}/OLD -> {live-uuid}/LIVE", result.stdout)
            moved = doc["native"]["repositories"][1]["destinations"]
            self.assertEqual((moved[2]["repository_id"], moved[2]["namespace"]), ("{np-uuid}", "KEEP"))

    def test_404_is_skipped_without_forget_missing(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement = self.write_placement(tmp)
            result = self.run_record(placement)
            self.assertEqual(result.returncode, 0, result.stderr)
            doc = json.loads(placement.read_text())
            moved = doc["native"]["repositories"][1]["destinations"]
            self.assertEqual(moved[0]["repository_id"], "{gone}")
            self.assertEqual((moved[1]["repository_id"], moved[1]["namespace"]), ("77", "88"))

    def test_404_with_forget_missing_clears_bitbucket_repository_id(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement = self.write_placement(tmp)
            result = self.run_record(placement, "--forget-missing")
            self.assertEqual(result.returncode, 0, result.stderr)
            doc = json.loads(placement.read_text())
            moved = doc["native"]["repositories"][1]["destinations"]
            self.assertIsNone(moved[0]["repository_id"])
            self.assertEqual(moved[0]["namespace"], "CORE")
            self.assertEqual((moved[1]["repository_id"], moved[1]["namespace"]), ("77", "88"))

    def test_check_exits_1_without_writing_when_stale_and_0_when_fresh(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement = self.write_placement(tmp)
            before = placement.read_text()
            result = self.run_record(placement, "--check")
            self.assertEqual(result.returncode, 1)
            self.assertEqual(placement.read_text(), before)
            self.assertEqual(self.run_record(placement).returncode, 0)
            self.assertEqual(self.run_record(placement, "--check").returncode, 0)

    def test_absent_and_other_providers_are_skipped_without_requests(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement = self.write_placement(tmp)
            result = self.run_record(placement)
            self.assertEqual(result.returncode, 0, result.stderr)
            seen = " ".join(path for path, _ in REQUESTS)
            self.assertNotIn("absent-gl", seen)
            self.assertNotIn("absent-bb", seen)
            doc = json.loads(placement.read_text())
            dests = doc["native"]["repositories"][0]["destinations"]
            self.assertEqual((dests[2]["repository_id"], dests[2]["namespace"]), ("5", "org-b"))
            self.assertEqual((dests[3]["repository_id"], dests[3]["namespace"]), ("9", "9"))
            self.assertEqual(dests[4]["repository_id"], "{absent}")

    def test_tokens_are_sent_as_headers(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement = self.write_placement(tmp)
            result = self.run_record(placement)
            self.assertEqual(result.returncode, 0, result.stderr)
            gl = [h for p, h in REQUESTS if p.startswith("/projects/")]
            bb = [h for p, h in REQUESTS if p.startswith("/repositories/")]
            self.assertTrue(gl)
            self.assertTrue(bb)
            self.assertEqual(gl[0].get("Private-Token") or gl[0].get("PRIVATE-TOKEN"), GL_TOKEN)
            self.assertEqual(bb[0].get("Authorization"), "Bearer " + BB_TOKEN)

    def test_missing_placement_exits_2(self):
        result = run_script(RECORD_SCRIPT, [], self.env())
        self.assertEqual(result.returncode, 2)
        self.assertIn("PLACEMENT_FILE", result.stderr)

    def test_placement_file_env_var_is_the_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            placement = self.write_placement(tmp)
            result = run_script(RECORD_SCRIPT, [], self.env(PLACEMENT_FILE=str(placement)))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("{live-uuid}", placement.read_text())


if __name__ == "__main__":
    unittest.main()
