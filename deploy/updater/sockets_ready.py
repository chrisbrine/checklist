"""Verify a fresh broker bind before running the host's authenticated health probe."""
import stat
import time
from pathlib import Path


def generation(paths):
    result = {}
    for path in paths:
        try:
            info = Path(path).lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISSOCK(info.st_mode):
            result[path] = (info.st_dev, info.st_ino, info.st_ctime_ns)
    return result


def wait_ready(paths, previous):
    for _ in range(100):
        fresh = generation(paths)
        if all(path in fresh and fresh[path] != previous.get(path) for path in paths):
            return
        time.sleep(0.1)
    raise RuntimeError("broker sockets did not rebind")
