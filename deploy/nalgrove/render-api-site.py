#!/usr/bin/env python3
"""Render the private API site from the release's deployment_routes() JSON on stdin."""

import argparse
import json
import re
import sys
from pathlib import Path

DOCUMENTS = {
    "/v1/commands/media_item_create",
    "/v1/commands/media_item_update",
    "/v1/commands/media_intake_preview",
}
HEADERS = (
    "Accept", "Authorization", "Cache-Control", "Checklist-Challenge-Id",
    "Checklist-Command-Admission", "Checklist-Command-Id", "Checklist-Device-Id",
    "Checklist-Signature", "Content-Encoding", "Content-Type", "If-Match", "If-None-Match",
    "Last-Event-ID", "Mcp-Method", "Mcp-Name", "Mcp-Protocol-Version", "Mcp-Session-Id",
)
WHOLE_PATH = re.compile(r"/(?:[a-z0-9_-]+|\{[a-z][a-z0-9_]*\})(?:/(?:[a-z0-9_-]+|\{[a-z][a-z0-9_]*\}))*")
PCHAR = r"(?:[A-Za-z0-9_~!$&'()+,;=:@-]|%(?:20|[8-9A-F][0-9A-F]))"
SEGMENT = rf"(?:{PCHAR}|\.{PCHAR})(?:{PCHAR}|\.){{0,510}}"


def deployment_groups(routes):
    seen = {}
    groups = {}
    for route in routes:
        method, path, access = (route[key] for key in ("method", "path", "access"))
        pair = (method, path)
        if access not in {"Client", "Operator", "ShimPrivate"}:
            raise ValueError("unknown route class")
        if method not in {"GET", "POST", "DELETE"} or not WHOLE_PATH.fullmatch(path):
            raise ValueError("invalid method or path template")
        if pair in seen and seen[pair] != access:
            raise ValueError("conflicting route classes")
        seen[pair] = access
        if access != "Client" or (path == "/mcp" and method != "POST"):
            continue
        if path in {"/readyz", "/health/ready", "/metrics"} or path.startswith("/v1/host/hooks/"):
            raise ValueError("private surface in Client registry")
        pattern = "/".join(SEGMENT if part.startswith("{") else part for part in path.split("/"))
        groups.setdefault((method, path in DOCUMENTS), set()).add(pattern)
    if seen.get(("GET", "/healthz")) != "Client" or seen.get(("POST", "/mcp")) != "Client":
        raise ValueError("expected liveness and MCP routes")
    return groups


def render(routes, prep):
    # Keep the explicit cleartext refusal and the closed object origin.
    cleartext = prep[prep.index("http://"):prep.index("\n\nchecklist.")]
    site = [
        "# Generated from the 3I deployment registry. Install only after 8A qualification.",
        cleartext,
        "checklist-objects.{$DOMAIN} {",
        "\ttls internal",
        "\tlog {",
        "\t\toutput discard",
        "\t}",
        "\trespond 404",
        "}",
        "checklist.{$DOMAIN} {",
        "\ttls internal",
        "\tlog {",
        "\t\toutput discard",
        "\t}",
        "\t@outside not remote_ip 192.168.86.0/24 100.64.0.0/10",
        "\t@bad_authority expression `!{http.request.hostport}.matches("
        "'(?i)^checklist[.]nalgrove[.]home[.]arpa(:443)?$')`",
        "\t@target_too_long expression `size(bytes({http.request.uri})) > 16384`",
        "\t@encoded_body expression `{http.request.header.Content-Encoding} != '' && "
        "!{http.request.header.Content-Encoding}.matches('(?i)^[ ]*identity[ ]*$')`",
    ]
    matches = []
    for index, ((method, document), paths) in enumerate(sorted(deployment_groups(routes).items())):
        name = f"@client_{index}"
        regex = "^(?:" + "|".join(sorted(paths)) + ")(?:\\?.*)?$"
        site.append(f"\t{name} expression `{{http.request.method}} == '{method}' && "
                    f"{{http.request.uri}}.matches({json.dumps(regex)})`")
        matches.append((name, 8388608 if document else 1048576))
    for i, _ in enumerate(HEADERS):
        site.append(f"\t@keep_{i} expression `{{vars.up_{i}}} != ''`")
    site += [
        "\troute {",
        "\t\trespond @outside 403",
        "\t\trespond @bad_authority 421",
        "\t\trespond @target_too_long 414",
        "\t\trespond @encoded_body 415",
    ]
    for name, limit in matches:
        site += [
            f"\t\thandle {name} {{",
            "\t\t\troute {",
            "\t\t\t\trequest_body {",
            f"\t\t\t\t\tmax_size {limit}",
            "\t\t\t\t}",
            "\t\t\t\timport checklist_api_proxy",
            "\t\t\t}",
            "\t\t}",
        ]
    site += ["\t\trespond 404", "\t}", "\thandle_errors {", "\t\trespond {err.status_code}", "\t}", "}"]
    proxy = ["(checklist_api_proxy) {", "\tvars {"]
    for i, field in enumerate(HEADERS):
        proxy.append(f'\t\tup_{i} "{{http.request.header.{field}}}"')
    proxy += ["\t}", "\trequest_header -*"]
    for i, field in enumerate(HEADERS):
        proxy.append(f'\trequest_header @keep_{i} {field} "{{vars.up_{i}}}"')
    proxy += [
        "\treverse_proxy https://server:8443 {",
        "\t\theader_up Host checklist.nalgrove.home.arpa",
        "\t\theader_up -X-Forwarded-*",
        "\t\theader_up -User-Agent",
        "\t\ttransport http {",
        "\t\t\tversions 1.1",
        "\t\t\tcompression off",
        "\t\t\ttls_server_name checklist.nalgrove.home.arpa",
        "\t\t\ttls_trust_pool file /data/caddy/pki/authorities/local/root.crt",
        "\t\t\tdial_timeout 2s",
        "\t\t\ttls_timeout 3s",
        "\t\t}",
        "\t}",
        "}",
    ]
    return "\n".join(proxy + [""] + site)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prep_site", type=Path)
    args = parser.parse_args()
    try:
        print(render(json.load(sys.stdin), args.prep_site.read_text()))
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(1, f"Cannot generate Checklist site ({type(error).__name__}).\n")
