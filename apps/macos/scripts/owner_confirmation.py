#!/usr/bin/env python3
"""Relay the forward driver's exact verifier receipt to the local owner app."""
import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import ssl
import subprocess
import sys
import time

VERIFIER = Path(__file__).resolve().parents[3] / "server/crates/checklist-difftest/src/move_verify"
sys.path.insert(0, str(VERIFIER))
from evidence import Refusal, canonical, decode, write_json

LIMIT = 16_384
PURPOSE = "owner-cutover-approval"


def approval_for(body, scratch, app):
    proof = decode(body)
    candidates = [file.parent for file in scratch.glob("attempt-*/signed-verification.json")
                  if file.stat().st_size <= LIMIT and canonical(decode(file.read_bytes())) == canonical(proof)]
    if len(candidates) != 1:
        raise ValueError("The receipt does not name one attempt in the approved workspace")
    attempt = candidates[0]
    input_file = attempt / "owner-approval-input.json"
    output_file = attempt / "owner-app-approval.json"
    write_json(input_file, {"purpose": PURPOSE, "verification": proof})
    subprocess.run([app, "--sign-promotion-approval", input_file, output_file], check=True, timeout=30)
    with output_file.open("rb") as signed:
        approval = signed.read(LIMIT + 1)
    if len(approval) > LIMIT:
        raise ValueError("The app returned a decision above the driver limit")
    return approval


class OperatorServer(HTTPServer):
    approved = False

    def get_request(self):
        connection, address = super().get_request()
        connection.settimeout(10)
        return connection, address


class ConfirmationHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/ready":
            self.send_error(404)
            return
        ready = str(os.getpid()).encode("ascii")
        self.send_response(200)
        self.send_header("Content-Length", str(len(ready)))
        self.end_headers()
        self.wfile.write(ready)

    def do_POST(self):
        try:
            size = int(self.headers.get("Content-Length", 0))
            if self.path != "/confirm" or not 0 < size <= LIMIT:
                self.send_error(400)
                return
            approval = approval_for(self.rfile.read(size), self.server.scratch, self.server.app)
        except (OSError, ValueError, Refusal, subprocess.SubprocessError):
            self.send_error(409, "Owner signing did not complete")
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(approval)))
        self.end_headers()
        self.wfile.write(approval)
        self.server.approved = True

    def log_message(self, format, *args):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("app", "scratch", "tls-cert", "tls-key"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--deadline", type=int, required=True)
    args = parser.parse_args()
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(args.tls_cert, args.tls_key)
    with OperatorServer(("127.0.0.1", args.port), ConfirmationHandler) as server:
        server.app = args.app.resolve(strict=True)
        server.scratch = args.scratch.resolve(strict=True)
        server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
        deadline = time.monotonic() + args.deadline
        while not server.approved and (remaining := deadline - time.monotonic()) > 0:
            server.timeout = remaining
            server.handle_request()
        return 0 if server.approved else 1


if __name__ == "__main__":
    sys.exit(main())
