"""Web preparation checks split from check-preparation.py."""

import re
import shlex
import subprocess

WEB_PROBES = (
    ("https", "443", "GET", "/", "404 closed-v1"),
    ("https", "443", "GET", "/v1/workspace/bootstrap", "404 closed-v1"),
    ("https", "443", "GET", "/v1/events", "404 closed-v1"),
    ("https", "443", "POST", "/v1/commands/prepare-probe", "404 closed-v1"),
    ("http", "80", "GET", "/", "404 "),
    ("http", "80", "POST", "/v1/commands/prepare-probe", "404 "),
)
WEB_HOST = "checklist-web.example.invalid"
WEB_FAILURES = ("open-browser-site", "stuck-stream")


def web_fence_fixture():
    probes = "".join(
        "verify_closed_route " + shlex.join((WEB_HOST, *probe)) + "\n" for probe in WEB_PROBES
    )
    return r"""
    die() { printf '%s\n' "$*" >&2; exit 1; }
    ok() { :; }
    DOMAIN=example.invalid
    state="$1"
    fixture_case="$2"
    object_unit=checklist-object-listener.service
    stat() { printf '0 644\n'; }
    unit_property() { printf 'not-found\n'; }
    close_runtime_ingress() { :; }
    verify_closed_listener() { :; }
    verify_closed_route() {
        [[ "$1" == checklist-web.example.invalid ]] || return 0
        printf 'probe %s %s %s %s\n' "$1" "$2" "$4" "$5"
        [[ "$fixture_case" != open-browser-site ]] || die 'web site still open'
    }
    route() { :; }
    close_web() {
        printf 'close web admission\n'
        printf 'stop gateway\n'
        [[ "$fixture_case" != stuck-stream ]] || die 'browser stream still open'
    """ + probes + r"""
    }
    web_close() { close_web; }
    stop_services() { printf 'stop %s\n' "$*"; }
    stop_edge() { printf 'stop edge\n'; }
    rollback isolate
    """


def run(shell, script, arguments=()):
    return subprocess.run(
        [shell, "-s", "--", *arguments], input=script, text=True,
        capture_output=True, timeout=15, check=False,
    )


def expect(result, code, lines):
    assert result.returncode == code, (result.returncode, result.stderr)
    assert result.stdout.splitlines() == lines, result.stdout


def check_web_close(functions, scope):
    scope.mkdir()
    inventory = scope / "ingress.conf"
    base = "shared enabled\nobjects disabled\nprivate-hooks disabled\n"
    close = ["close web admission", "stop gateway"]
    probes = [f"probe {WEB_HOST} {scheme} {method} {path}"
              for scheme, _, method, path, _ in WEB_PROBES]
    stopped = ["stop postgres garage", "stop server recovery garage-tls", "stop edge"]
    fixture = functions + web_fence_fixture()
    for setting in ("disabled", "enabled", None):
        inventory.write_text(base + (f"web {setting}\n" if setting else ""))
        expect(run("bash", fixture, [str(scope), "closed"]), 0, close + probes + stopped)
    for scenario in WEB_FAILURES:
        result = run("bash", fixture, [str(scope), scenario])
        expect(result, 1, close + (probes[:1] if scenario == "open-browser-site" else []))
    inventory.write_text(base + "web disabled\nweb enabled\n")
    expect(run("bash", fixture, [str(scope), "closed"]), 1, [])
    inventory.write_text(base + "web other\n")
    expect(run("bash", fixture, [str(scope), "closed"]), 1, [])
    return 7


def load_manage_functions(stack):
    source = (stack / "manage.sh").read_text()
    end = source.index('\ncase "${1:-}" in')
    guard = '\nif [[ "${BASH_SOURCE[0]}" != "$0" ]]; then return 0; fi'
    if guard in source[:end]:
        end = source.index(guard)
    return "set -euo pipefail\n" + source[source.index("\ncompose() {"):end]


def web_enabled_in_inventory(stack, require_web):
    inventory = (stack / "ingress.conf.example").read_text()
    return require_web or bool(re.search(r"(?m)^\s*web\s", inventory))
