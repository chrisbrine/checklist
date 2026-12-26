"""Read the actual target through one read-only repeatable PostgreSQL snapshot."""

from contextlib import contextmanager
import os
import subprocess

from evidence import canonical, decode, exact, require, sha
from move_limits import LIMITS
from move_progress import pulse


SESSION_DEADLINES = ("transaction_timeout", "statement_timeout", "lock_timeout",
                     "idle_in_transaction_session_timeout", "idle_session_timeout")
TRANSPORT_TIMERS = ("tcp_keepalives_idle", "tcp_keepalives_interval", "tcp_keepalives_count",
                    "tcp_user_timeout", "client_connection_check_interval")
MOVE_TIMEOUTS = SESSION_DEADLINES + TRANSPORT_TIMERS
# Explicit zero keepalive intervals can fail in libpq's Linux socket setup.
CLIENT_DEFAULTS = "connect_timeout=10 keepalives=0 tcp_user_timeout=0"
MOVE_FORMAT = {
    "array_nulls": "on", "backslash_quote": "safe_encoding", "bytea_output": "hex", "client_encoding": "UTF8",
    "datestyle": "ISO,MDY", "extra_float_digits": "1", "intervalstyle": "postgres", "lc_monetary": "C",
    "lc_numeric": "C", "lc_time": "C", "quote_all_identifiers": "off", "search_path": "pg_catalog,pg_temp",
    "standard_conforming_strings": "on", "timezone": "UTC", "timezone_abbreviations": "Default",
    "transform_null_equals": "off", "xmlbinary": "base64", "xmloption": "content",
}

def literal(value):
    require("\0" not in value, "invalid PostgreSQL query parameter")
    return "'" + value.replace("'", "''") + "'"


def identifier(value):
    require(type(value) is str and value and "\0" not in value, "invalid PostgreSQL identifier")
    return '"' + value.replace('"', '""') + '"'


def relation(name):
    require(name and all(char in "abcdefghijklmnopqrstuvwxyz_" for char in name), "invalid relation name")
    return "checklist." + name


class Postgres:
    def __init__(self, process):
        self.process = process
        self.serial = 0

    def send(self, text):
        self.process.stdin.write(text.encode() + b"\n")
        self.process.stdin.flush()

    def rows(self, sql):
        self.serial += 1
        end = f"move_verify_end_{self.serial}".encode()
        self.send(sql + ";\n\\echo " + end.decode())
        limit = LIMITS["verifier_row_bytes"]
        while data := self.process.stdout.readline(limit + 1):
            if data.rstrip(b"\n") == end:
                return
            require(len(data) <= limit and data.endswith(b"\n"), "PostgreSQL evidence frame exceeds its bound")
            yield decode(data)
            pulse("postgres-readback", "rows", every=4096)
        require(False, "PostgreSQL verification query failed")

    def one(self, sql):
        results = list(self.rows(sql))
        require(len(results) == 1, "expected one PostgreSQL verification row")
        return results[0]

    def staged(self, path):
        return self.rows(
            f"""SELECT json_build_array(ordinal,encode(identity,'hex'),source_order,encode(line,'hex'))
                FROM checklist.move_import_rows WHERE part={literal(path)} ORDER BY ordinal"""
        )

@contextmanager
def postgres():
    settings = dict.fromkeys(MOVE_TIMEOUTS, "0") | MOVE_FORMAT
    options = " ".join(f"-c {name}={value}" for name, value in settings.items())
    command = ["psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1", "-v", "FETCH_COUNT=1000",
               "--dbname", f"{CLIENT_DEFAULTS} options='{options}'"]
    with subprocess.Popen(command, env=os.environ | {"PGCLIENTENCODING": "UTF8"},
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
        read = Postgres(process)
        try:
            # search_path is a SQL list. Preserve the spelling of the other settings,
            # including locale names and the time zone abbreviation set named Default.
            read.send("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; " + " ".join(
                f"SET LOCAL {name}={literal(value) if name in MOVE_FORMAT and name != 'search_path' else value};"
                for name, value in settings.items()))
            expected = dict.fromkeys(SESSION_DEADLINES, "0") | MOVE_FORMAT | {
                "datestyle": "ISO, MDY", "search_path": "pg_catalog, pg_temp",
                "server_encoding": "UTF8",
            }
            checks = " AND ".join(f"current_setting('{name}')={literal(value)}" for name, value in expected.items())
            require(read.one(f"SELECT to_jsonb({checks})") is True, "destination cannot pin move session settings")
            yield read
        finally:
            if process.poll() is None:
                process.kill()


def require_isolated(db, service_role):
    require(db.one(f"""
        SELECT to_jsonb(NOT pg_is_in_recovery() AND session_user <> {literal(service_role)}
           AND EXISTS (SELECT FROM pg_roles WHERE rolname={literal(service_role)})
           AND NOT EXISTS (SELECT FROM pg_roles WHERE rolcanlogin AND rolname<>session_user
                           AND has_database_privilege(oid,current_database(),'CONNECT'))
           AND NOT EXISTS (SELECT FROM pg_stat_activity WHERE datname=current_database()
                           AND pid<>pg_backend_pid()
                           AND (backend_type IS NULL OR
                                backend_type IN ('client backend','logical replication worker')))
           AND NOT EXISTS (SELECT FROM pg_subscription WHERE subdbid=(SELECT oid FROM pg_database
                           WHERE datname=current_database()) AND subenabled))
        """) is True, "destination has another login, client, or subscription")
    db.send("SET LOCAL synchronous_commit=on;")
    require(db.one("""
        SELECT to_jsonb(current_setting('synchronous_commit')='on'
             AND current_setting('fsync')='on' AND current_setting('full_page_writes')='on')
        """) is True, "destination does not support durable commits")


def service_read(db, role):
    db.send(f"SET LOCAL ROLE {identifier(role)};")
    require(db.one("""
        SELECT jsonb_build_array(current_user, (SELECT to_jsonb(t.id) FROM checklist.tickets t LIMIT 1))
        """)[0] == role, "service-role ticket read failed")


JOURNAL_SQL = """
SELECT json_build_object(
    'server',i.server_id,'incarnation',i.incarnation,'mode',i.admission_mode,
    'event_head',i.event_head::text,'event_floor',i.event_floor::text,
    'authority_epoch',i.authority_epoch,'event_window_epoch',i.event_window_epoch,
    'backup_keep_count',i.backup_keep_count,'desktop_activated',i.codex_desktop_activated_at IS NOT NULL,
    'integration_check_interval_hours',i.integration_check_interval_hours,
    'integration_settings_revision',i.integration_settings_revision,
    'stage_budget_valid',m.reserved_bytes>=0 AND m.reserved_bytes<m.staging_budget,
    'staging_budget',m.staging_budget::text,'reserved_bytes',m.reserved_bytes::text,
    'installation_unchanged',encode(sha256(convert_to((to_jsonb(i)-'admission_mode')::text,'UTF8')),'hex'),
    'move_import_unchanged',encode(sha256(convert_to((to_jsonb(m)-'approved_evidence')::text,'UTF8')),'hex'),
    'promotion_boundary_unchanged',encode(sha256(convert_to((to_jsonb(b)-'promoted_at')::text,'UTF8')),'hex'),
    'target_incarnation',m.target_incarnation,'source_incarnation',m.source_incarnation,
    'source_snapshot',encode(m.source_snapshot,'hex'),'source_fence',m.source_fence,
    'source_fence_sha256',encode(m.source_fence_digest,'hex'),
    'capture_sha256',encode(m.source_capture_manifest,'hex'),'manifest_sha256',encode(m.manifest_digest,'hex'),
    'build',encode(m.target_build,'hex'),'bucket',m.bucket,
    'object_namespace',encode(m.object_namespace,'hex'),
    'namespace_sha256',encode(sha256(uuid_send(m.namespace_token)),'hex'),
    'namespace_verified',m.namespace_verified,'projected',encode(m.projected_digest,'hex'),
    'approved',m.approved_evidence IS NOT NULL,'approved_evidence',encode(m.approved_evidence,'hex'),
    'verification_run',v.details->>'run_id','verifier_build',v.details->>'verifier_build',
    'verification_marker_valid',v.revision=1 AND v.project_id IS NULL AND v.subject_id IS NULL AND
       v.state IS NULL AND v.created_at IS NULL AND v.payload_id IS NULL AND
       v.details = jsonb_build_object('run_id',v.details->>'run_id','verifier_build',v.details->>'verifier_build')
       AND (SELECT count(*) FROM checklist.internal_receipts WHERE family='move_verification')=1,
    'promotion_snapshot',encode(b.source_snapshot_id,'hex'),'promotion_fence',b.source_fence_id,
    'promotion_incarnation',b.target_incarnation,'promoted',b.promoted_at IS NOT NULL,'promoted_at',b.promoted_at,
    'semantic_write_seen',b.semantic_write_seen,'external_effect_admitted',b.external_effect_admitted)
FROM checklist.installation i
CROSS JOIN checklist.move_import m
CROSS JOIN checklist.promotion_boundary b
LEFT JOIN checklist.internal_receipts v ON v.id='move-independent-verification' AND v.family='move_verification'
"""


def verify_journal(db, bundle, destination):
    actual = db.one(JOURNAL_SQL)
    manifest = bundle.manifest
    expected = {
        "server": destination["server"], "incarnation": destination["incarnation"],
        "target_incarnation": destination["incarnation"], "promotion_incarnation": destination["incarnation"],
        "source_incarnation": manifest["source_incarnation"],
        "source_snapshot": manifest["source_snapshot_id"], "promotion_snapshot": manifest["source_snapshot_id"],
        "source_fence": manifest["source_fence_id"], "promotion_fence": manifest["source_fence_id"],
        "source_fence_sha256": bundle.capture.fence_sha, "capture_sha256": bundle.capture.manifest_sha,
        "manifest_sha256": bundle.manifest_sha, "mode": "read_only", "event_floor": "0",
        "event_head": str(max(int(manifest["event_head"]), int(manifest["sqlite_event_high_water"]))),
        "bucket": destination["bucket"], "build": destination["build"], "namespace_verified": True,
        "authority_epoch": 1, "event_window_epoch": 0, "backup_keep_count": 2, "desktop_activated": False,
        "integration_check_interval_hours": 48, "integration_settings_revision": 1,
        "stage_budget_valid": True,
        "object_namespace": sha(canonical(["checklist-move-object-store-v1", destination["endpoint"].rstrip("/"),
                                           destination["bucket"]])),
        "projected": projection_digest(bundle, destination),
        "approved": False, "approved_evidence": None, "verification_marker_valid": True, "promoted": False, "promoted_at": None, "semantic_write_seen": False, "external_effect_admitted": False,
    }
    differences = set(expected) - {name for name, value in expected.items() if exact(actual[name], value)}
    require(not differences, "promotion journal mismatch: " + ", ".join(sorted(differences)))
    verify_parts(db, bundle, destination["incarnation"])
    return actual


def projection_digest(bundle, destination):
    target = destination_statement(destination)
    parts = [[key, list(bytes.fromhex(part["sha256"])), str(part["record_count"]), str(part["bytes"])]
             for key, part in sorted(bundle.files.items())]
    return sha(canonical([
        "checklist-move-projection-v9", target, list(bytes.fromhex(bundle.manifest_sha)),
        list(bytes.fromhex(bundle.manifest["source_snapshot_id"])), bundle.manifest["sqlite_event_high_water"], parts,
    ]))


def destination_statement(destination):
    return {"server": destination["server"], "incarnation": destination["incarnation"],
            "build": list(bytes.fromhex(destination["build"]))}


def import_prefix(bundle, incarnation):
    return f"system/imports/{incarnation}/{bundle.manifest_sha}/"


def verify_parts(db, bundle, incarnation):
    prefix = import_prefix(bundle, incarnation)
    expected = {key: [part["sha256"], part["bytes"], part["record_count"],
                      prefix + part["sha256"] if key.startswith("managed/") else None]
                for key, part in bundle.files.items()}
    actual = dict(db.rows(
        """SELECT json_build_array(path,json_build_array(encode(digest,'hex'),bytes::text,row_count,object_key))
           FROM checklist.move_import_parts"""
    ))
    require(exact(actual, expected), "PostgreSQL part journal differs")
    require(db.one(
        """SELECT to_jsonb(count(*)) FROM checklist.move_import_rows r
           JOIN checklist.move_import_parts p ON r.part=p.path WHERE p.object_key IS NOT NULL"""
    ) == 0, "unexpected staged row in object part")
