#!/usr/bin/env python3
"""Check Fleet's Checklist preparation without starting its runtime."""

import argparse
import hashlib
import os
import re
import runpy
import shlex
import socket
import subprocess
import tempfile
import time
import tomllib
from pathlib import Path

from check_web_preparation import (
    check_web_close, expect, load_manage_functions, run, web_enabled_in_inventory,
)


MOCK_GATE_CLOSURE = r"""
    save_gate_intent() { [[ "$*" == "- -" ]] || die 'unexpected Checklist gate intent'; }
    mock_gate_closure() {
        case "$*" in
            'nft flush set inet fleet_app_access checklist_object_endpoints')
                printf 'close objects\n'
                [[ "$fixture_case" != objects-gate-failed && "$fixture_case" != both-gates-failed ]]
                ;;
            'nft flush set inet fleet_app_access checklist_api_ports')
                printf 'close direct API\n'
                [[ "$fixture_case" != api-gate-failed && "$fixture_case" != both-gates-failed ]]
                ;;
            *) die 'unexpected firewall command' ;;
        esac
    }
"""


CLOSED_GATES = ["close objects", "close direct API"]


def check_rollback(functions, stack, scope):
    fixture = r"""
    die() { printf '%s\n' "$*" >&2; exit 1; }
    ok() { :; }
    DOMAIN=example.invalid
    state="$1"
    object_port="$2"
    private_port="$3"
    fixture_case="$4"
    fixture_mode="${5:-replace}"
    object_unit=checklist-object-listener.service
    stat() { printf '0 644\n'; }
    check_backup() { [[ "$fixture_case" != exposed-backup ]] || die 'backup exposed'; }
    verify_backup_identity() { :; }
    unit_property() {
        case "$2" in
            LoadState)
                if [[ "$1" == checklist-private-ingress.service && "$fixture_case" == missing-unit ]]; then
                    printf 'not-found\n'
                else
                    printf 'loaded\n'
                fi
                ;;
            UnitFileState) printf 'disabled\n' ;;
            KillMode) printf 'control-group\n' ;;
            ActiveState) printf 'inactive\n' ;;
            MainPID) printf '0\n' ;;
            TriggeredBy|ControlGroup) : ;;
            *) die "unexpected unit property" ;;
        esac
    }
    timeout() {
        shift 3
        case "$1" in
            nft) mock_gate_closure "$@" ;;
            systemctl) printf 'close %s\n' "$3" ;;
            ip)
                if [[ "$fixture_case" != not-local ]]; then
                    printf '1: lo inet %s scope host lo\n' "$7"
                fi
                ;;
            ss)
                if [[ "$fixture_case" == wildcard && "$*" == *":$private_port" ]]; then
                    printf 'udp UNCONN 0 0 0.0.0.0:%s 0.0.0.0:*\n' "$private_port"
                fi
                ;;
            python3)
                printf 'listener %s %s\n' "$3" "$4"
                command "$@"
                ;;
            *) die "unexpected probe command" ;;
        esac
    }
    route() { printf 'route\n'; }; close_web() { :; }; web_close() { close_web; }
    verify_closed_route() {
        printf 'probe %s %s %s %s\n' "$1" "$2" "$4" "$5"
        [[ "$fixture_case" != shared-open || "$1" != checklist-objects.example.invalid ]] ||
            die 'route still open'
    }
    stop_services() {
        printf 'stop %s\n' "$*"
        [[ "$fixture_case" != fence-failed || "$1" != postgres ]] || die 'service still running'
    }
    stop_edge() { printf 'stop edge\n'; }
    start_runtime() { printf 'start %s\n' "$1"; }
    rollback "$fixture_mode"
    """
    stop_ingress = CLOSED_GATES + [
        "close checklist-object-listener.service", "close checklist-private-ingress.service", "route",
        "probe checklist.example.invalid https GET /health/live",
        "probe checklist.example.invalid https POST /mcp",
        "probe checklist-objects.example.invalid https PUT /checklist-managed/staging/rollback-probe",
        "probe checklist.example.invalid http POST /mcp",
        "probe checklist-objects.example.invalid http GET /",
    ]
    fenced = ["stop postgres garage", "stop server recovery garage-tls", "stop edge"]
    config = scope / "ingress.conf"
    with socket.socket() as objects, socket.socket() as private:
        for listener in (objects, private):
            listener.bind(("127.0.0.1", 0))
            listener.listen()
        object_port, private_port = (sock.getsockname()[1] for sock in (objects, private))
        listener_probes = [
            f"listener 127.0.0.1 {object_port}", f"listener 127.0.0.1 {private_port}",
        ]
        ready_to_fence = stop_ingress + listener_probes

        def rollback(case, mode="replace"):
            return run("bash", functions + MOCK_GATE_CLOSURE + fixture,
                       [str(scope), str(object_port), str(private_port), case, mode])

        expect(rollback("missing-inventory"), 1, [])
        config.write_text(
            f"shared enabled\nobjects 127.0.0.1 {object_port}\nprivate-hooks 127.0.0.1 {private_port}\n"
        )
        expect(rollback("exposed-backup"), 1, [])
        for case in ("objects-gate-failed", "api-gate-failed", "both-gates-failed"):
            result = rollback(case)
            expect(result, 1, CLOSED_GATES)
            assert "cannot close all Checklist firewall gates" in result.stderr
        result = rollback("both-open")
        expect(result, 1, ready_to_fence)
        assert "object ingress is closed" in result.stderr and "private ingress is closed" in result.stderr
        objects.close()
        result = rollback("private-open")
        expect(result, 1, ready_to_fence)
        assert "object ingress is closed" not in result.stderr and "private ingress is closed" in result.stderr
        private.close()
        expect(rollback("both-closed", "isolate"), 0, ready_to_fence + fenced)
        expect(rollback("both-closed"), 0, ready_to_fence + fenced + ["start compatible"])
        expect(rollback("shared-open"), 1, stop_ingress[:-2])
        expect(rollback("fence-failed"), 1, ready_to_fence + [fenced[0]])
        expect(rollback("missing-unit"), 1, CLOSED_GATES + stop_ingress[2:3])
        expect(rollback("wildcard"), 1, stop_ingress + listener_probes[:1])
        expect(rollback("not-local"), 1, stop_ingress)
        config.write_text((stack / "ingress.conf.example").read_text())
        expect(rollback("disabled-listeners"), 0,
               CLOSED_GATES + stop_ingress[2:3] + stop_ingress[4:] + fenced + ["start compatible"])
        config.write_text("shared enabled\nobjects 127.0.0.999 443\nprivate-hooks disabled\n")
        expect(rollback("bad-address"), 1, [])
    return 16


def check_route_noop(functions, stack):
    fixture = r"""
    state="$1"
    sites="$1"
    stack="$1"
    die() { printf '%s\n' "$*" >&2; exit 1; }
    ok() { printf '%s\n' "$*"; }
    cmp() { return 0; }
    install() { die 'identical route tried to write a file'; }
    timeout() { die 'identical route contacted Caddy'; }
    route
    """
    expect(run("bash", functions + fixture, [str(stack)]), 0, ["the installed Checklist site matches"])
    return 1


def check_schema(functions):
    ledger = "1:0011:true\n"
    fixture = r"""
    die() { printf '%s\n' "$*" >&2; exit 1; }
    compose() { printf 'postgres-container\n'; }
    timeout() { printf '1:0011:true\n'; }
    sha256sum() { shasum -a 256; }
    ledger_digest="$1"
    verify_live_schema
    """
    match = hashlib.sha256(ledger.encode()).hexdigest()
    expect(run("bash", functions + fixture, [match]), 0, [])
    expect(run("bash", functions + fixture, ["a" * 64]), 1, [])
    return 2


def check_startup(functions):
    fixture = r"""
    backup=/synthetic/backup
    CHECKLIST_SETTINGS_DIR=/synthetic/settings
    die() { printf '%s\n' "$*" >&2; exit 1; }
    check_backup() {
        printf 'check backup %s\n' "$backup"
        [[ "$fixture_case" != exposed-backup ]] || die 'backup exposed'
        [[ "$fixture_case" != exposure-after-api || "$api_ready" != yes ]] || die 'backup exposed'
    }
    verify_backup_identity() { [[ "$fixture_case" != missing-key ]] || die 'backup key missing'; }
    stage_api_certificate() {
        printf 'stage TLS %s\n' "$1"
        [[ "$fixture_case" != invalid-tls ]] || die 'TLS staging refused'
    }
    compose() {
        printf 'compose %s\n' "$*"
        case "$fixture_case:$*" in
            relay-config:*' config '*|relay-unready:*' up '*garage-tls|relay-invalid:*' exec '*) return 1 ;;
        esac
    }
    stop_services() { printf 'stop %s\n' "$*"; }
    runtime_compose() {
        if [[ "$1" == ps ]]; then
            printf '%s-container\n' "${*: -1}"
        else
            printf 'compose %s\n' "$*"
        fi
    }
    attach_network() { :; }; monitor_tokens() { :; }
    timeout() {
        shift 3
        if [[ "$1" == nft ]]; then mock_gate_closure "$@"; return; fi
        if [[ "$*" == 'systemctl reset-failed synthetic-edge.service' ]]; then return 0; fi
        if [[ "$*" == 'systemctl start synthetic-edge.service' ]]; then printf 'start edge\n'; return; fi
        case "$2:$3" in
            exec:server-container)
                [[ "$fixture_case" != api-unready ]] || return 1
                api_ready=yes
                ;;
            inspect:--format) printf '%s\n' "$inspect_state" ;;
            exec:recovery-container)
                local helpers='
                    readlink() { printf "/usr/local/bin/checklist-server\n"; }
                    cat() { [[ "$1" == /run/checklist-recovery/ready && "$1" == "$ready_marker" ]] &&
                        printf "ready\n"; }
                '
                if [[ "$fixture_case" == worker-exits ]]; then inspect_state=false; fi
                ready_marker="$ready_marker" bash -eu -c "$helpers${*: -1}"
                ;;
            *) die "unexpected Docker command" ;;
        esac
    }
    sleep() {
        if [[ "$fixture_case" == process-only ]]; then SECONDS=100; fi
    }
    fixture_case="$1"
    topology="$2"
    edge_unit=synthetic-edge.service
    CHECKLIST_RELEASE_DIR=/synthetic/release
    wait_active_executable() { [[ "$*" == "$edge_unit $CHECKLIST_RELEASE_DIR/checklist-transfer-edge /run/checklist-object-edge/caddy.sock" ]]; }
    api_ready=no; inspect_state=true; ready_marker=''; web_admin=/nonexistent
    if [[ "$fixture_case" != process-only ]]; then ready_marker=/run/checklist-recovery/ready; fi
    prepare_web() { :; }; web_retire_admin_socket() { :; }
    verify_live_schema() { [[ "$fixture_case" != incompatible ]]; }
    start_runtime compatible
    """
    dependencies = CLOSED_GATES + [
        "check backup /synthetic/backup", "stage TLS /synthetic/settings/server",
        "compose up -d --wait --wait-timeout 70 --no-deps postgres garage",
    ]
    runtime = [
        "compose create server recovery",
        "compose up -d --no-deps server", "check backup /synthetic/backup", "compose up -d --no-deps recovery",
    ]
    relay = [
        "compose --profile objects config --quiet",
        "compose --profile objects up -d --wait --wait-timeout 70 --no-deps garage-tls",
        "compose --profile objects exec -T garage-tls caddy validate --adapter caddyfile --config /etc/caddy/Caddyfile",
    ]
    stopped = ["stop server recovery"]
    api_cases = (
        ("ready", 0, dependencies + runtime),
        ("api-unready", 1, dependencies + runtime[:2]),
        ("process-only", 1, dependencies + runtime + stopped),
        ("worker-exits", 1, dependencies + runtime + stopped),
        ("exposed-backup", 1, dependencies[:3]),
        ("missing-key", 1, dependencies[:3]),
        ("invalid-tls", 1, dependencies[:4]),
        ("exposure-after-api", 1, dependencies + runtime[:3] + stopped),
        ("incompatible", 1, dependencies + ["stop postgres garage"]),
    )
    object_cases = (
        ("ready", 0, dependencies + relay + runtime + ["start edge"]),
        ("incompatible", 1, dependencies + ["stop postgres garage"]),
        ("relay-config", 1, dependencies + relay[:1]),
        ("relay-unready", 1, dependencies + relay[:2]),
        ("relay-invalid", 1, dependencies + relay),
        ("objects-gate-failed", 1, CLOSED_GATES),
    )
    for topology, cases in (("api", api_cases), ("objects", object_cases)):
        for case, code, lines in cases:
            expect(run("bash", functions + MOCK_GATE_CLOSURE + fixture, [case, topology]), code, lines)
    return len(api_cases) + len(object_cases)


def check_tls_reload(functions):
    fixture = r"""
    SECRETS_DIR=/synthetic/fleet
    die() { printf '%s\n' "$*" >&2; exit 1; }
    runtime_compose() {
        [[ "$*" == "ps --status running --quiet server" ]] || die 'wrong service'
        if [[ "$case_name" != stopped ]]; then printf 'api-container\n'; fi
    }
    stage_api_certificate() {
        printf 'stage TLS %s\n' "$1"
        [[ "$case_name" != rejected ]] || die 'TLS staging refused'
        staged=yes
    }
    verify_api_certificate() {
        [[ "${signalled:-}" == yes ]] || die 'verification ran before SIGHUP'
        printf 'verify TLS %s %s\n' "$1" "$2"
        [[ "$case_name" != reload-failed ]]
    }
    timeout() {
        shift 3
        case "$1:$2:$3:$5" in
            docker:inspect:--format:api-container)
                if [[ "$case_name" == wrong-mount ]]; then
                    printf '/wrong/server\n'
                else
                    printf '%s/checklist/runtime/slot/server\n' "$SECRETS_DIR"
                fi
                ;;
            docker:kill:--signal:api-container)
                [[ "$4" == HUP ]] || die 'wrong signal'
                [[ "${staged:-}" == yes ]] || die 'SIGHUP ran before staging'
                signalled=yes
                printf 'signal HUP\n' >&2
                ;;
            *) die 'unexpected command' ;;
        esac
    }
    case_name="$1"
    reload_api_certificate
    """
    relative = "/synthetic/fleet/checklist/runtime/slot/server"
    stage = f"stage TLS {relative}"
    verified = [stage, f"verify TLS api-container {relative}"]
    for case, code, lines, signalled in (
        ("rotated", 0, verified, True),
        ("reload-failed", 1, verified, True),
        ("rejected", 1, [stage], False),
        ("stopped", 0, [], False),
        ("wrong-mount", 1, [], False),
    ):
        result = run("bash", functions + fixture, [case])
        expect(result, code, lines)
        assert ("signal HUP" in result.stderr) == signalled
    return 5


def check_api_open(functions):
    fixture = r"""
    api_host=checklist.nalgrove.home.arpa
    api_port=8443
    case_name="$1"
    die() { printf '%s\n' "$*" >&2; exit 1; }
    ok() { printf '%s\n' "$*"; }
    runtime_compose() {
        [[ "$case_name" != stopped ]] || return 0
        printf '%s-container\n' "$5"
    }
    running_api_settings() { printf '/synthetic/settings\n'; }; verify_live_schema() { :; }
    verify_api_certificate() { [[ "$case_name" != certificate ]]; }
    wait_recovery_ready() {
        [[ "$case_name" != recovery && "$1" == recovery-container ]] || return 1
        ready=yes
    }
    timeout() {
        shift 3
        case "$1:$2" in
            systemctl:is-active)
                [[ "$case_name" != watch && "$4" == checklist-api-cert.path ]]
                ;;
            docker:exec)
                [[ "$3" == server-container ]] || die 'wrong API container'
                case "${*: -1}" in
                    https://checklist.nalgrove.home.arpa:8443/healthz) [[ "$case_name" != live ]] ;;
                    http://127.0.0.1:8081/readyz) [[ "$case_name" != operator ]] ;;
                    *) die 'wrong API health URL' ;;
                esac
                ;;
            nft:add)
                [[ "$*" == "nft add element inet fleet_app_access checklist_api_ports { 8443 }" &&
                    "${ready:-}" == yes ]] || die 'wrong API gate or opened before recovery checks'
                printf 'open direct API\n'
                ;;
            *) die 'unexpected command' ;;
        esac
    }
    open_api
    """
    expect(run("bash", functions + fixture, ["ready"]), 0, [
        "open direct API", "Checklist API is open on checklist.nalgrove.home.arpa:8443",
    ])
    for name in ("stopped", "watch", "certificate", "live", "operator", "recovery"):
        expect(run("bash", functions + fixture, [name]), 1, [])
    return 7


def check_relay_compose(source):
    match = re.search(r"^  garage-tls:\n((?:^ {4,}[^\n]*\n)+)", source, re.M)
    assert match, "missing garage-tls Compose service"
    service = match[1]
    assert re.search(r"^    image: caddy:[\w.-]+@sha256:[0-9a-f]{64}$", service, re.M), "unpinned stock Caddy image"
    assert "    profiles: [objects]\n" in service, "relay must use only the objects profile"
    assert "    networks: [data]\n" in service and re.search(r"^  data: \{internal: true\}$", source, re.M), \
        "relay must use only the internal data network"
    assert not re.search(r"^    (ports|network_mode):", service, re.M), "relay must have no host publication"
    return 1


def check_relay_files(stack):
    compose = check_relay_compose((stack / "compose.yml").read_text())
    config = (stack / "garage-tls.caddy").read_text()
    global_options, site, site_body = config.partition("\nhttps://garage-tls:9443 {")
    assert site, "missing relay HTTPS site"
    global_directives = {line.strip() for line in global_options.splitlines()}
    for directive in (
        "admin off", "auto_https off", "exclude http.log.access http.handlers.reverse_proxy http.log.error http.log.trace",
    ):
        assert directive in global_directives, f"missing relay option: {directive}"
    directives = {line.strip() for line in site_body.splitlines()}
    assert "tls /run/garage-tls/chain.pem /run/garage-tls/key.pem" in directives, "relay requires explicit TLS"
    assert "reverse_proxy http://garage:3900" in directives, "relay must preserve signed requests to Garage"
    assert not re.search(r"^\s*log(?:\s|$)", site_body, re.M), "relay has an access log"
    assert tomllib.loads((stack / "server-objects.toml.example").read_text()) == {
        "s3_endpoint": "https://garage-tls:9443", "s3_ca_file": "/run/fleet/s3-ca.pem",
    }, "objects slot must use the relay with its scoped CA"
    return compose + 2


def check_backup_format(stack, scope):
    guard = runpy.run_path(str(stack / "check-backup.py"))
    scan = guard["backup_files"]
    root = scope / "backup-format"
    root.mkdir()
    scan(str(root))
    generation = root / "generation"
    generation.mkdir()
    backup = generation / "artifact"
    field = b"A" * 43
    header = b"age-encryption.org/v1\n-> X25519 " + field + b"\n" + field + b"\n--- " + field + b"\n"
    backup.write_bytes(header + bytes(32))
    scan(str(root))
    for damaged in (b"synthetic plaintext", header[:22], header + bytes(31)):
        backup.write_bytes(damaged)
        try:
            scan(str(root))
        except ValueError as error:
            assert "age X25519 header" in str(error)
        else:
            raise AssertionError("invalid backup file passed")

    backup.write_bytes(header + bytes(32))
    (root / "linked").symlink_to(generation)
    try:
        scan(str(root))
    except ValueError as error:
        assert "linked directory" in str(error)
    else:
        raise AssertionError("symlink passed in backup root")
    return 6


def check_backup_views(stack):
    guard = runpy.run_path(str(stack / "check-backup.py"))
    mount = guard["Mount"]
    backup = "/backups/checklist"
    pool = mount("0:47", "/", "/mnt/pool", ["rw"], "btrfs", "/dev/fixture-pool")
    mounts = [
        mount(pool.device, "/", "/pool", ["ro"], pool.kind, pool.source),
        mount(pool.device, "/backups", "/alias", ["ro"], pool.kind, pool.source),
        mount(pool.device, backup, "/renamed", ["ro"], pool.kind, pool.source),
        mount(pool.device, backup + "/nested", "/child", ["ro"], pool.kind, pool.source),
        mount(pool.device, backup + "-elsewhere", "/sibling", ["ro"], pool.kind, pool.source),
        mount("0:82", backup, "/other-filesystem", ["ro"], "btrfs", "/dev/fixture-other"),
    ]
    coordinates = guard["coordinates"]("/mnt/pool" + backup, [pool])
    assert coordinates == ("0:47", backup)
    assert list(guard["views"](mounts, *coordinates)) == [
        "/pool/backups/checklist", "/alias/checklist", "/renamed", "/child",
    ]
    assert not guard["empty_mask"](Path("/nonexistent"), "/pool/backups/checklist", mounts)
    return 3


def check_candidate_receipt(functions, scope):
    fixture = r"""
    die() { printf '%s\n' "$*" >&2; exit 1; }
    realpath() { printf '%s\n' "$3"; }
    sha256sum() { shasum -a 256; }
    state="$1"
    SECRETS_DIR="$state/fixture-settings"
    select_candidate "$2" synthetic
    """
    names = ["checklist-server", "checklist-recovery-guard", "server.toml", "recovery.toml"]
    release, guard, server, recovery = (hashlib.sha256(name.encode()).hexdigest() for name in names)
    artifacts = scope / "releases" / release
    settings = scope / "fixture-settings" / "checklist/runtime/synthetic"
    files = [
        artifacts / names[0], artifacts / names[1],
        settings / "server" / names[2], settings / "recovery" / names[3],
    ]
    for name, path in zip(names, files):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(name)
    receipt = artifacts / "verified-settings" / "synthetic"
    receipt.parent.mkdir()
    legacy_record = f"api {server} {recovery} - {'a' * 64}"
    receipt.write_text(legacy_record + "\n")
    expect(run("bash", functions + fixture, [str(scope), release]), 1, [])
    receipt.write_text(f"{legacy_record} {guard}\n")
    expect(run("bash", functions + fixture, [str(scope), release]), 0, [])
    files[1].write_text("changed")
    result = run("bash", functions + fixture, [str(scope), release])
    expect(result, 1, [])
    assert "digest mismatch for approved recovery guard binary" in result.stderr
    return 3


def check_backup_probe(stack):
    script = (stack / "probe.sh").read_text()
    probe = Path(__file__).resolve()
    for path, code, state in [(probe, 0, "up"), (probe.parent, 1, "down"), (None, 1, "down")]:
        if path is not None:
            assert path.stat().st_size > 0
        path_value = shlex.quote(str(path) if path else "")
        fixture = f"manifest_fixture={path_value}\n" + r"""
        psql() { cat >/dev/null; printf '%s\n' "$manifest_fixture"; }
        push() { printf '%s %s\n' "$1" "$2"; }
        """
        program = script.replace('case "${1:-}" in', fixture + 'case "${1:-}" in')
        program = program.replace('path="/mnt/pool/backups/checklist/$manifest"', 'path="$manifest"')
        expect(run("sh", program, ["recovery"]), code, [f"backup-age {state}"])
    return 3


def check_mount_guard(stack, scope):
    fixture = Path(__file__).with_name("recovery-guard-fixture.c")
    system_uapi = Path("/usr/include/linux/btrfs.h")
    options = []
    if not system_uapi.is_file():
        header = scope / "linux" / "btrfs.h"
        header.parent.mkdir()
        header.write_text(
            "#define BTRFS_FSID_SIZE 16\n"
            "#define BTRFS_IOC_FS_INFO 0x8400941fUL\n"
            "struct btrfs_ioctl_fs_info_args { unsigned char fsid[BTRFS_FSID_SIZE]; };\n"
        )
        options = ["-I", str(scope)]
    guard = scope / "guard-fixture"
    compile_flags = ["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", *options]
    guard_object = scope / "recovery-guard.o"
    fixture_object = scope / "guard-fixture.o"
    commands = [
        [
            *compile_flags, "-Dopen=fixture_open", "-Dioctl=fixture_ioctl", "-Dexecl=fixture_execl",
            "-c", str(stack / "recovery-guard.c"), "-o", str(guard_object),
        ],
        [*compile_flags, "-c", str(fixture), "-o", str(fixture_object)],
        ["cc", str(guard_object), str(fixture_object), "-o", str(guard)],
    ]
    for command in commands:
        subprocess.run(command, timeout=15, check=True)
    for case in ("correct", "missing", "not-btrfs", "replaced-before", "replaced-after", "unchecked"):
        mount = scope / case
        mount.mkdir(mode=0o700)
        opened = mount / "opened"
        foreign = mount / "foreign"
        detached = mount / "detached"
        opened.mkdir(mode=0o700)
        foreign.mkdir(mode=0o700)
        # The synthetic host lookup saw the expected directory before the
        # guard gets a chance to open it in the container.
        approved_inode = opened.stat().st_ino
        success = case in {"correct", "replaced-after"}
        result = subprocess.run(
            [str(guard)], capture_output=True, text=True, timeout=5, check=False,
            env={
                **os.environ,
                "CHECKLIST_RECOVERY_START": "unchecked" if case == "unchecked" else "guarded-v1",
                "FIXTURE_CASE": case,
                "FIXTURE_ROOT": str(opened),
                "FIXTURE_FOREIGN": str(foreign),
                "FIXTURE_DETACHED": str(detached),
            },
        )
        expect(result, 0 if success else 1, ["WORKER_ADOPTED_FD"] if success else [])
        if case in {"replaced-before", "replaced-after"}:
            assert detached.stat().st_ino == approved_inode
            assert (detached / "fd-write").is_file() == success
            assert not (opened / "fd-write").exists()
        else:
            assert (opened / "fd-write").is_file() == success
        assert not (foreign / "fd-write").exists()
    expect(run("sh", (stack / "recovery-entrypoint.sh").read_text()), 1, [])
    return 7


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require-web", action="store_true",
                        help="require web-close fixtures, including against old inventories")
    parser.add_argument("stack", type=Path, help="path to Fleet's stacks/checklist")
    args = parser.parse_args()
    stack = args.stack.resolve()
    started = time.monotonic()
    scope = Path(tempfile.mkdtemp(prefix="checklist-8a-prep-check-"))
    functions = load_manage_functions(stack)
    try:
        cases = sum((
            check_rollback(functions, stack, scope),
            check_route_noop(functions, stack),
            check_schema(functions),
            check_startup(functions),
            check_tls_reload(functions),
            check_api_open(functions),
            check_relay_files(stack),
            check_backup_format(stack, scope),
            check_backup_views(stack),
            check_candidate_receipt(functions, scope),
            check_backup_probe(stack),
            check_mount_guard(stack, scope),
        ))
        if web_enabled_in_inventory(stack, args.require_web):
            cases += check_web_close(functions, scope / "web")
        print(f"{cases} preparation cases passed in {time.monotonic() - started:.2f}s")
    finally:
        print(f"Fixture files: {scope}")


if __name__ == "__main__":
    main()
