import hashlib
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path


TAURI = Path(__file__).resolve().parents[1]
TRIPLE = "x86_64-pc-windows-msvc"
NAME = "opspub-db-agent.exe"
STAGED = TAURI / "target/db-agent-candidate" / f"opspub-db-agent-{TRIPLE}.exe"
EXE = Path(sys.argv.pop(1)).resolve() if len(sys.argv) > 1 else STAGED
MARKER = "SYNTHETIC_DB36B_SECRET"
REF = "cr_2b78c920-13c7-4e6c-bcee-11c3ce6d218d"
CONNECTION = {"connection_ref": REF, "timeoutMs": 1}
OBJECT = {"namespace": "public", "name": "synthetic_table"}


def request(number, method, params):
    return {
        "jsonrpc": "2.0",
        "id": f"00000000-0000-4000-8000-{number:012x}",
        "method": method,
        "params": params,
    }


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").digest()


NEGOTIATE = request(1, "agent.negotiate", {"supportedVersions": [1]})


class CandidateTests(unittest.TestCase):
    def call_exe(self, payload, args=(), expected_exit=0):
        # Use a minimal environment and a synthetic value to test non-disclosure.
        env = {"SystemRoot": os.environ["SystemRoot"], "DB_PASSWORD": MARKER}
        result = subprocess.run(
            [str(EXE), *args], input=payload, capture_output=True, env=env, timeout=15
        )
        self.assertEqual(result.returncode, expected_exit)
        self.assertEqual(result.stderr, b"")
        self.assertNotIn(MARKER.encode(), result.stdout)
        self.assertNotIn(REF.encode(), result.stdout)
        return [json.loads(line) for line in result.stdout.splitlines()]

    def exchange(self, *frames):
        payload = b"".join(
            frame if isinstance(frame, bytes) else json.dumps(frame).encode() + b"\r\n"
            for frame in frames
        )
        responses = self.call_exe(payload)
        self.assertEqual(len(responses), len(frames))
        for frame, response in zip(frames, responses):
            self.assertEqual(response["jsonrpc"], "2.0")
            if isinstance(frame, dict):
                self.assertEqual(response["id"], frame["id"])
        return responses

    def test_handshake_and_no_capabilities(self):
        discovery = request(2, "agent.capabilities", {})
        responses = self.exchange(discovery, NEGOTIATE, discovery)
        self.assertEqual(responses[0]["error"]["code"], -32002)
        self.assertEqual(responses[1]["result"], {"protocolVersion": 1})
        self.assertEqual(responses[2]["result"], {"capabilities": []})

    def test_incompatible_version_ends_session(self):
        bad_version = request(2, "agent.negotiate", {"supportedVersions": [2]})
        payload = json.dumps(bad_version) + "\n" + json.dumps(NEGOTIATE) + "\n"
        responses = self.call_exe(payload.encode())
        self.assertEqual(len(responses), 1)
        self.assertEqual(responses[0]["id"], bad_version["id"])
        self.assertEqual(responses[0]["error"]["code"], -32001)

    def test_repeat_negotiation_ends_session(self):
        discovery = request(3, "agent.capabilities", {})
        for versions in ([1], [2]):
            with self.subTest(versions=versions):
                repeat = request(2, "agent.negotiate", {"supportedVersions": versions})
                payload = "".join(json.dumps(frame) + "\n" for frame in (NEGOTIATE, repeat, discovery))
                responses = self.call_exe(payload.encode())
                self.assertEqual(responses, [
                    {"jsonrpc": "2.0", "id": NEGOTIATE["id"], "result": {"protocolVersion": 1}},
                    {"jsonrpc": "2.0", "id": repeat["id"], "error": {"code": -32600, "message": "Invalid Request"}},
                ])

    def test_read_only_actions_and_reference_replay(self):
        read_methods = [
            ("db.testConnection", {}),
            ("db.listNamespaces", {"page": {}}),
            ("db.listObjects", {"namespace": "public", "page": {}}),
            ("db.inspectObject", {"object": OBJECT, "page": {}}),
            ("db.readRows", {"object": OBJECT, "page": {"limit": 1}}),
        ]
        calls = []
        for number, (method, extra) in enumerate(read_methods, 2):
            ref = f"cr_00000000-0000-4000-8000-{number:012x}"
            connection = {**CONNECTION, "connection_ref": ref}
            params = {"connection": connection, **extra} if extra else connection
            calls.append(request(number, method, params))
        calls.append(request(7, calls[0]["method"], calls[0]["params"]))
        responses = self.exchange(NEGOTIATE, *calls)
        self.assertEqual([item["error"]["code"] for item in responses[1:]], [-32003] * 5 + [-32004])

    def test_sensitive_fields_paths_and_arbitrary_actions(self):
        fields = {"password", "credentials", "username", "dsn", "path", "command", "sql", "token"}
        bad = [("db.testConnection", {**CONNECTION, field: MARKER}) for field in sorted(fields)]
        bad += [
            ("agent.capabilities", {"password": MARKER}),
            ("agent.negotiate", {"supportedVersions": [1], "path": MARKER}),
            ("db.testConnection", {**CONNECTION, "connection_ref": MARKER}),
            ("db.readRows", {"connection": CONNECTION, "object": {**OBJECT, "path": MARKER}, "page": {}}),
            ("db.readRows", {"connection": CONNECTION, "object": OBJECT, "page": {"sql": MARKER}}),
            ("db.readRows", {"connection": CONNECTION, "object": OBJECT, "page": {"cursor": REF.replace("cr_", "cur_")}}),
        ]
        for value in (fr"C:\{MARKER}", fr"\\host\{MARKER}", f"postgres://{MARKER}", f"pwd={MARKER}", f"SELECT {MARKER}"):
            bad.append(("db.listObjects", {"connection": CONNECTION, "namespace": value, "page": {}}))
            bad.append(("db.readRows", {"connection": CONNECTION, "object": {**OBJECT, "name": value}, "page": {}}))
        calls = [request(number, method, params) for number, (method, params) in enumerate(bad, 2)]
        calls += [request(100, method, {"command": MARKER}) for method in ("db.execute", "db.writeRows", "agent.exec")]
        responses = self.exchange(NEGOTIATE, *calls)
        self.assertEqual([item["error"]["code"] for item in responses[1:]], [-32602] * len(bad) + [-32601] * 3)

    def test_timeout_budget_and_cancellation(self):
        low = request(2, "db.testConnection", {**CONNECTION, "timeoutMs": 0})
        high = request(3, "db.testConnection", {**CONNECTION, "timeoutMs": 60001})
        read = request(4, "db.testConnection", CONNECTION)
        cancel = request(5, "agent.cancel", {"requestId": read["id"]})
        self_cancel = request(6, "agent.cancel", {"requestId": request(6, "", {})["id"]})
        responses = self.exchange(NEGOTIATE, low, high, read, cancel, self_cancel)
        self.assertEqual([response["error"]["code"] for response in responses[1:4]], [-32602, -32602, -32003])
        self.assertEqual(responses[4]["result"], {"outcome": "notPending"})
        self.assertEqual(responses[5]["error"]["code"], -32602)

    def test_argument_framing_and_duplicate_fields(self):
        self.assertEqual(self.call_exe(b"", [MARKER], expected_exit=1), [])
        self.assertEqual(self.call_exe(b"x" * 4096 + b"\n", expected_exit=1), [])
        self.assertEqual(self.call_exe(b"{", expected_exit=1), [])
        duplicate = json.dumps(request(2, "db.testConnection", CONNECTION))
        duplicate = duplicate.replace('"timeoutMs": 1', '"timeoutMs": 1, "timeoutMs": 2')
        responses = self.exchange(NEGOTIATE, b"\xff\n", duplicate.encode() + b"\n")
        self.assertEqual(responses[1]["error"]["code"], -32700)
        self.assertEqual(responses[2]["error"]["code"], -32602)

    def test_external_binary_manifest_and_artifact(self):
        base = json.loads((TAURI / "tauri.conf.json").read_text(encoding="utf-8"))
        overlay = json.loads((TAURI / "tauri.conf.db-agent-candidate.json").read_text(encoding="utf-8"))
        self.assertEqual(base["mainBinaryName"], "OpsPub")
        self.assertNotIn("externalBin", base["bundle"])
        self.assertEqual(overlay["bundle"], {"externalBin": ["target/db-agent-candidate/opspub-db-agent"]})
        self.assertEqual(set(overlay), {"$schema", "bundle"})
        if EXE != STAGED:
            self.assertEqual(EXE.name, NAME)
        self.assertEqual(digest(EXE), digest(STAGED))


if __name__ == "__main__":
    unittest.main(verbosity=2)
