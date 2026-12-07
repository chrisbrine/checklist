import json
import os
from pathlib import Path
import ssl
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.request import HTTPSHandler, ProxyHandler, Request, build_opener

from owner_confirmation import ConfirmationHandler, OperatorServer, approval_for, write_json


class ConfirmationTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="checklist-owner-confirmation-", dir="/private/tmp"))
        self.addCleanup(self.retire_root)
        self.attempt = self.root / "attempt-00000000-0000-4000-8000-000000000001"
        self.attempt.mkdir(mode=0o700)
        self.proof = {"signature": [2], "statement": {"destination": "fixture"}}
        write_json(self.attempt / "signed-verification.json", self.proof)

    def retire_root(self):
        target = Path.home() / ".Trash" / self.root.name
        self.root.rename(target)
        self.assertFalse(self.root.exists())
        self.assertTrue(target.is_dir())

    def sign(self, args, **options):
        app, command, payload, output = args
        self.assertEqual((app, command), ("/fixture/ChecklistApp", "--sign-promotion-approval"))
        self.assertEqual(payload.stat().st_mode & 0o777, 0o600)
        self.assertEqual(json.loads(payload.read_bytes()),
                         {"purpose": "owner-cutover-approval", "verification": self.proof})
        self.assertEqual(options, {"check": True, "timeout": 30})
        write_json(output, {"statement": {"device": "fixture"}, "signature": [3]})

    def test_refuses_receipt_for_another_attempt(self):
        with patch("owner_confirmation.subprocess.run") as app:
            with self.assertRaisesRegex(ValueError, "does not name one attempt"):
                approval_for(b'{"statement":{"destination":"other"}}', self.root, "/fixture/ChecklistApp")
        app.assert_not_called()

    def test_bounded_tls_handoff_and_duplicate_input_refusal(self):
        key, cert = self.root / "tls.key", self.root / "tls.pem"
        subprocess.run(["/usr/bin/openssl", "req", "-x509", "-nodes", "-newkey", "ec",
                        "-pkeyopt", "ec_paramgen_curve:prime256v1", "-keyout", key, "-out", cert,
                        "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1", "-days", "1"],
                       check=True, capture_output=True, timeout=10)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        client = build_opener(ProxyHandler({}), HTTPSHandler(context=ssl.create_default_context(cafile=cert)))
        with OperatorServer(("127.0.0.1", 0), ConfirmationHandler) as server:
            server.app, server.scratch = "/fixture/ChecklistApp", self.root
            server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                base = f"https://127.0.0.1:{server.server_port}"
                with client.open(base + "/ready", timeout=3) as response:
                    self.assertEqual(response.read(), str(os.getpid()).encode())
                invalid = Request(base + "/confirm", b'{"statement":{},"statement":{}}')
                with self.assertRaises(HTTPError) as refused:
                    client.open(invalid, timeout=3)
                with refused.exception as reply:
                    self.assertEqual(reply.code, 409)
                with patch("owner_confirmation.subprocess.run", self.sign):
                    with client.open(Request(base + "/confirm", json.dumps(self.proof).encode()), timeout=3) as reply:
                        self.assertEqual(json.load(reply), {"statement": {"device": "fixture"}, "signature": [3]})
                self.assertTrue(server.approved)
            finally:
                server.shutdown()
                thread.join(timeout=3)
                self.assertFalse(thread.is_alive())


if __name__ == "__main__":
    unittest.main()
