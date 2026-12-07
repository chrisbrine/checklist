#!/usr/bin/env python3
"""Private forward move and independent source inspection."""

import argparse
import os
from pathlib import Path
import signal
import sys

from evidence import Directory, Refusal, canonical, path_is_within, require
from move_progress import Interrupted, PreserveVerification, preserve_signal
from rehearsal import operate
from verify import verify


def configuration(path):
    path = Path(path)
    with Directory(path.parent) as directory:
        profile, digest = directory.json(path.name, 1024 * 1024)
    scratch = Path(profile["scratch"])
    with Directory(scratch) as directory:
        info = os.fstat(directory.fd)
        require(info.st_uid == os.geteuid() and not info.st_mode & 0o077, "private workspace required")
    for value in (profile.get("capture"), profile.get("bundle"), profile.get("preserved", {}).get("root")):
        if value is not None:
            require(not path_is_within(scratch, value), "workspace would write inside sealed inputs")
    return profile, digest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("rehearse", "cutover", "verify-source"))
    parser.add_argument("--profile", required=True)
    args = parser.parse_args()

    def interrupt(_signal, _frame):
        raise Interrupted("move interrupted")

    try:
        profile, digest = configuration(args.profile)
        signal.signal(signal.SIGTERM, interrupt)
        signal.signal(signal.SIGUSR1, preserve_signal)
        if args.action == "verify-source":
            result = verify(profile, source_only=True)
        else:
            result = operate(profile, digest, args.action)
        if args.action == "cutover":
            try:
                fields = ("elapsed_ns", "stop_to_durable_ns")
                log = {name: result[name] for name in fields}
                if result.get("already_completed"):
                    log["already_completed"] = True
                os.write(sys.stdout.fileno(), canonical(log) + b"\n")
            except OSError:
                pass
        else:
            sys.stdout.buffer.write(canonical(result) + b"\n")
        return 0
    except PreserveVerification as error:
        print(f"7Ac {args.action}: {error}", file=sys.stderr)
        return 75
    except (Exception, KeyboardInterrupt) as error:
        detail = str(error) if isinstance(error, (Refusal, Interrupted)) else type(error).__name__
        print(f"7Ac {args.action}: {detail}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
