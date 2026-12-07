"""Wait for the exact parallel qualification handoff after verified readback."""

import os
import re
import select
import time

from evidence import Directory, Refusal, exact, require
from move_progress import PreserveVerification, emit


RELEASE = "promotion-release.json"
DIGEST = re.compile(r"[0-9a-f]{64}\Z")


def await_promotion(profile, root, result, *, profile_sha256):
    deadline = profile.get("promotion_gate_deadline")
    if deadline is None:
        return
    expected = {
        "attempt": root.name, "profile_sha256": profile_sha256,
        "target_graph_sha256": result["target_graph_sha256"],
        "verifier_build": result["identity"]["verifier_build"],
    }
    emit("promotion-wait", 1, "check")
    try:
        require(type(deadline) is int and 0 < deadline < 2**63, "invalid promotion gate deadline")
        wait_for_release(root, deadline, expected)
    except (OSError, Refusal, ValueError) as error:
        raise PreserveVerification("the verified import is retained at the promotion gate") from error


def wait_for_release(root, deadline, expected):
    queue = select.kqueue()
    try:
        with Directory(root) as directory:
            info = os.fstat(directory.fd)
            require(info.st_uid == os.geteuid() and info.st_mode & 0o077 == 0,
                    "promotion gate directory is not private")
            change = select.kevent(directory.fd, filter=select.KQ_FILTER_VNODE, flags=select.KQ_EV_ADD,
                                   fflags=select.KQ_NOTE_WRITE)
            queue.control([change], 0, 0)
            while True:
                remaining = deadline - time.time()
                require(remaining > 0, "promotion gate expired")
                if directory.exists(RELEASE):
                    validate_release(directory.json(RELEASE, 8192)[0], expected)
                    emit("promotion-released", 1, "check")
                    return
                queue.control(None, 1, remaining)
    finally:
        queue.close()


def validate_release(receipt, expected):
    require(type(receipt) is dict and set(receipt) == set(expected) | {"opening_sha256", "reconnect_sha256"},
            "promotion release fields differ")
    require(all(exact(receipt[key], value) for key, value in expected.items()),
            "promotion release is for another verified attempt")
    for lane in ("opening_sha256", "reconnect_sha256"):
        require(type(receipt[lane]) is str and DIGEST.fullmatch(receipt[lane]),
                "promotion release is missing lane qualification evidence")
