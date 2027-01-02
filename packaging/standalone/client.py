"""Unprivileged verification and trust for the two local native endpoints."""
import hashlib
import hmac
import os
import secrets
import socket
import ssl
import subprocess
from pathlib import Path

from provision import API_PORT, EDGE_PORT, verify


def keyring(action, key, value=None):
    args = ["secret-tool", action]
    if action == "store":
        args += ["--label=Checklist local installation"]
    args += ["application", "checklist", "installation", key]
    result = subprocess.run(args, input=value, capture_output=True, timeout=15)
    if result.returncode:
        raise RuntimeError("Unlock Secret Service before using this installation")
    return result.stdout.rstrip(b"\n")


def probe_keyring():
    probe = "probe-" + secrets.token_hex(16)
    token = secrets.token_hex(32).encode()
    keyring("store", probe, token)
    try:
        if not hmac.compare_digest(keyring("lookup", probe), token):
            raise RuntimeError("Secret Service readback mismatch")
    finally:
        keyring("clear", probe)


def connect(doc, role, address="127.0.0.1"):
    port = {"api": API_PORT, "edge": EDGE_PORT}[role]
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(cadata=doc["ca"])
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    with socket.create_connection((address, port), 3) as raw:
        with context.wrap_socket(raw, server_hostname="localhost") as stream:
            leaf = hashlib.sha256(stream.getpeercert(True)).hexdigest()
            if leaf != doc[role + "_pin"]:
                raise ValueError("wrong service certificate")
            if role == "api":
                stream.sendall(f"GET /health/live HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n".encode())
                if not stream.recv(128).startswith(b"HTTP/1.1 200"):
                    raise RuntimeError("client liveness refused")
    return True


def open_local(path):
    if os.geteuid() == 0:
        raise ValueError("Use a normal desktop session")
    for item in [path, *path.parents, *(path / f for f in ("public", "pin", "profile", "signature"))]:
        info = item.lstat()
        if item.is_symlink() or info.st_uid or info.st_mode & 0o022:
            raise ValueError("untrusted installer handoff")
    pin = (path / "pin").read_text()
    doc = verify(path, pin)
    probe_keyring()
    for role in ("api", "edge"):
        connect(doc, role)
    return doc


if __name__ == "__main__":
    open_local(Path("/var/lib/checklist-local/public"))
    print("Local installation verified. Secret Service is available.")
