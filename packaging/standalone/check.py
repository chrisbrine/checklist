"""NIC-less qualification using only empty, disposable storage."""
import fcntl
import os
import socket
import ssl
import struct
from pathlib import Path

from client import connect
from provision import EDGE_PORT, ROOT, create, folder, verify
from runtime import load, running
from services import admin, stop


def refused(operation):
    try:
        operation()
    except (ValueError, RuntimeError, ConnectionError, ssl.SSLError, FileNotFoundError):
        return
    raise AssertionError("operation should have failed closed")


def queue_checks():
    with socket.create_connection(("127.0.0.1", EDGE_PORT), 2) as sock:
        if sock.getsockopt(socket.IPPROTO_TCP, socket.TCP_INFO, 1) != b"\x01":
            raise AssertionError("TCP_INFO unavailable")
        pending = fcntl.ioctl(sock, 0x5411, bytes(4))
        if struct.unpack("i", pending)[0]:
            raise AssertionError("unexpected pending bytes")


def listeners():
    for table in ("tcp", "tcp6"):
        for line in Path("/proc/net", table).read_text().splitlines()[1:]:
            columns = line.split()
            if columns[3] == "0A" and columns[1].split(":")[0] != "0100007F":
                raise AssertionError("non-loopback listener")
    if set(os.listdir("/sys/class/net")) != {"lo"}:
        raise AssertionError("external interface present")


def check_roles():
    if any(name.startswith("system.posix_acl") for name in os.listxattr(ROOT / "handoff")):
        raise AssertionError("handoff inherits additional permissions")
    from database import as_role
    from provision import run
    for role, other in (("api", "recovery/age"), ("edge", "api/identity"),
                        ("recovery", "api/cursor"), ("guard", "edge/key"),
                        ("api", "migration/database")):
        refused(lambda: run(["test", "-r", ROOT / other], **as_role(role)))


def qualify():
    os.umask(0o077)
    public = Path("/tmp/installation")
    folder(public)
    refused(lambda: load(public))
    with running(public, "127.0.0.1", True) as stack:
        doc = load(public)
        listeners()
        queue_checks()
        check_roles()
        refused(create)
        refused(lambda: verify(public, "0" * 64))
        refused(lambda: connect(dict(doc, api_pin=doc["edge_pin"]), "api"))
        refused(lambda: connect(dict(doc, edge_pin=doc["api_pin"]), "edge"))
        node = admin("GetClusterStatus")["nodes"][0]["id"]
        stop(stack.children["guard"])
        refused(lambda: connect(doc, "edge"))
        connect(doc, "api")
        print("verified private listeners, roles, TCP queues, TLS and guard outage", flush=True)
    signature = public / "signature"
    signature.rename(public / "held")
    refused(lambda: load(public))
    (public / "held").rename(signature)
    with running(public, "127.0.0.1", False) as stack:
        if doc != load(public) or node != admin("GetClusterStatus")["nodes"][0]["id"]:
            raise ValueError("installation changed on restart")
        listeners()
        stack.check()
        print("verified persistence and service recovery", flush=True)


if __name__ == "__main__":
    qualify()
