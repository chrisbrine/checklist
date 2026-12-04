"""Independently check the writes allowed between verification and admission."""

from datetime import datetime, timedelta
from itertools import zip_longest

from evidence import canonical, exact, require, sha
from postgres import JOURNAL_SQL, postgres, service_read
from record_contract import time
from schema_audit import acl_digest
from target_checks import verify_empty_state


# These are the only relations written by Importer::record_promotion besides
# the journal. Compare all other values in these rows as well as the deadlines.
REPLAY = {
    "commands": ("replay_until", "q.legacy_digest IS NOT NULL AND q.state IN ('succeeded','failed')",
                 "q.replay_until IS NULL", "q.principal,q.command_id"),
    "operations": ("interruption_replay_until", "q.legacy_intent_digest IS NOT NULL",
                   "q.interruption_replay_until='infinity'::timestamptz", "q.id"),
}
OWNER_TABLES = {"identity_owner_state", "issuer_bindings", "issuer_keys"}


def replay_rows(db, table):
    column, legacy, unset, ordering = REPLAY[table]
    return db.rows(f"""
        SELECT jsonb_build_array(encode(sha256(convert_to((to_jsonb(q)-'{column}')::text,'UTF8')),'hex'),
                                 q.{column}, ({legacy}) AND ({unset}))
        FROM checklist.{table} q ORDER BY {ordering}
    """)


def read_replay(db):
    return {table: list(replay_rows(db, table)) for table in REPLAY}


def compare_replay(db, before, promoted_at):
    deadline = (datetime.fromisoformat(time(promoted_at)) + timedelta(days=30)).isoformat()
    for table, original in before.items():
        for old, new in zip_longest(original, replay_rows(db, table)):
            require(old is not None and new is not None, f"promotion changed {table} row count")
            expected = [old[0], deadline, False] if old[2] else old.copy()
            if expected[1] not in {None, "infinity"}:
                expected[1] = time(expected[1])
            if new[1] not in {None, "infinity"}:
                new[1] = time(new[1])
            require(exact(new, expected), f"promotion changed {table} outside the replay deadline delta")


def owner_rows(db):
    bindings = list(db.rows("""
        SELECT jsonb_build_array(id,principal,kind,generation,encode(public_key,'hex'),display_label,revoked_at)
        FROM checklist.issuer_bindings ORDER BY id COLLATE "C"
    """))
    keys = list(db.rows("""
        SELECT jsonb_build_array(issuer_id,generation,purpose,encode(public_key,'hex'),encode(fingerprint,'hex'),revoked_at)
        FROM checklist.issuer_keys ORDER BY issuer_id COLLATE "C",generation,purpose COLLATE "C"
    """))
    owner = list(db.rows("""
        SELECT jsonb_build_array(singleton,principal,encode(recovery_public_key,'hex'),initialized)
        FROM checklist.identity_owner_state
    """))
    return [bindings, keys, owner]


def validate_owner(rows, owner, statement):
    device, principal, key, recovery = (owner[name] for name in ("device", "principal", "signing_key", "recovery_key"))
    generation = 1
    require(exact((device, generation), (statement["owner_device"], statement["owner_generation"]))
            and isinstance(principal, str) and principal and type(generation) is int and generation > 0
            and len(key) == 130 and key.startswith("04") and len(recovery) == 130 and recovery.startswith("04")
            and recovery != key, "approval owner differs from the pinned setup")
    expected_keys = [[device, generation, "owner_signing", key, sha(bytes.fromhex(key)), None]]
    expected = [device, principal, "owner_device", generation, key, None, None]
    bindings, keys, state = rows
    require(exact(bindings, [expected]) and exact(keys, expected_keys)
            and exact(state, [[True, principal, recovery, True]]),
            "enrolled owner authority differs from the approved setup")


def verify_approval(result, approval):
    statement = approval["statement"]
    proof = result["promotion_proof"]
    require(exact(statement["destination"], proof["statement"]["destination"])
            and exact(statement["verification_digest"], list(bytes.fromhex(sha(canonical(proof))))),
            "owner approval is for another verified graph")


def verify_promotion(profile, result, approval, before):
    evidence = sha(canonical([result["promotion_proof"], approval]))
    with postgres() as db:
        journal = db.one(JOURNAL_SQL)
        promoted = journal["promoted_at"]
        require(promoted is not None, "promotion boundary was not committed")
        expected = result["target"]["journal"] | {
            "mode": "writable", "approved": True, "approved_evidence": evidence,
            "promoted": True, "promoted_at": promoted,
        }
        require(exact(journal, expected), "promotion journal, verification or write cutoff differs")
        verify_empty_state(db, except_tables=OWNER_TABLES)
        validate_owner(owner_rows(db), profile["owner"], approval["statement"])
        compare_replay(db, before, promoted)
        require(exact(acl_digest(db), profile["schema_acl_sha256"]), "promoted database grants differ")
        service_read(db, profile["service_role"])
    return {"approved_evidence": evidence, "promoted_at": promoted,
            "replay_rows": {table: len(rows) for table, rows in before.items()}}
