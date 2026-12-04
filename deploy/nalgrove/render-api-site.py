#!/usr/bin/env python3
"""Render the closed Checklist sites on Fleet's shared Caddy listener."""

import argparse
from pathlib import Path

REQUEST_LOGGERS = (
    "http.log.access", "http.handlers.reverse_proxy", "http.log.error", "http.log.trace",
)


def exclusion():
    return "exclude " + " ".join(REQUEST_LOGGERS)


def render(prep, *, site_only=False):
    if site_only:
        return prep.rstrip()
    return "{\n\tlog default {\n\t\t" + exclusion() + "\n\t}\n}\n\n" + prep.rstrip()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prep_site", type=Path, nargs="?")
    parser.add_argument("--profile", choices=("application", "recovery"), default="application",
                        help="both profiles keep the shared listener closed")
    output = parser.add_mutually_exclusive_group()
    output.add_argument("--site-only", action="store_true", help="emit the site for a Fleet import")
    output.add_argument("--log-exclude", action="store_true", help="print the exclusions for persistent log sinks")
    args = parser.parse_args()
    if args.log_exclude:
        print(exclusion())
    elif args.prep_site is None:
        parser.error("prep_site is required to render a site")
    else:
        try:
            print(render(args.prep_site.read_text(), site_only=args.site_only))
        except OSError as error:
            parser.exit(1, f"Cannot generate Checklist site ({type(error).__name__}).\n")
