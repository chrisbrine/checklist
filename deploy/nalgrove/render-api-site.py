#!/usr/bin/env python3
"""Render the closed Checklist sites on Fleet's shared Caddy listener."""

import argparse
from pathlib import Path

REQUEST_LOGGERS = (
    "http.log.access", "http.handlers.reverse_proxy", "http.log.error", "http.log.trace",
)

MAINTENANCE_SITE = """# The shared maintenance sites used while the application is stopped.
http://checklist.{$DOMAIN}, http://checklist-objects.{$DOMAIN} {
	log {
		output discard
	}
	respond 404
}

checklist.{$DOMAIN}, checklist-objects.{$DOMAIN} {
	tls internal
	header X-Checklist-Maintenance closed-v1
	log {
		output discard
	}
	@outside not remote_ip 192.168.86.0/24 100.64.0.0/10
	@waiting {
		host checklist.{$DOMAIN}
		method GET
		expression `{http.request.uri} in ['/healthz', '/health/live']`
	}
	route {
		respond @outside 403
		respond @waiting 503
		respond 404
	}
}
""".rstrip()


def exclusion():
    return "exclude " + " ".join(REQUEST_LOGGERS)


def render(prep, *, site_only=False):
    if prep.rstrip() != MAINTENANCE_SITE:
        raise ValueError("expected the fixed Checklist maintenance site")
    if site_only:
        return MAINTENANCE_SITE
    return "{\n\tlog default {\n\t\t" + exclusion() + "\n\t}\n}\n\n" + MAINTENANCE_SITE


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
        except (OSError, ValueError) as error:
            parser.exit(1, f"Cannot generate Checklist site ({type(error).__name__}).\n")
