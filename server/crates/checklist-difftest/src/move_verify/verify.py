"""Independent private move verifier and versioned promotion evidence."""

from contextlib import closing, contextmanager
import hashlib
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from uuid import UUID, uuid4

from bundle import Bundle
from capture import check_sidecars, compare_sqlite, open_capture, read_legacy_file, read_managed, uuid_text
from epic_references import COMPACT_REFERENCE_TABLES, read_compact_reference_proof, read_reference_proof
from evidence import Directory, Refusal, canonical, decode, exact, require, sha
from schema_audit import verify_definitions
from derived import VIEW_READS
from destination_limits import managed_refusals
from garage import Garage, verify_garage
from postgres import destination_statement, identifier, postgres, verify_journal
from projection_frames import application_frames
from projections import Ledger, SESSION_PROOF_JSON
from promotion_delta import read_replay
from inventory_streams import managed_at, managed_rows
from move_limits import LIMITS, LIMIT_TABLE
from move_progress import pulse
from record_contract import FAMILIES
from source_files import source_references
from source_preflight import Refusals, scan_source
from target_checks import (schema_relations, verify_application, verify_authority,
                           verify_no_measurement_checkpoints, verify_payloads, verify_schema)
from streams import EXPORT_REGISTRY, REDACTION_FILE


def check_preserved_capture(profile):
    config = profile["preserved"]
    with open_capture(profile["capture"], profile["fence"], profile["fence_sha256"]) as capture:
        allowed_roots = {config["root"], config.get("source_root", config["root"])}
        require(capture.manifest.get("sourceRoot") in allowed_roots, "capture source root differs from the preserved source")
        material = capture.material(defer_database=True, check_links=False)
        database = config.get("database", "checklist.sqlite")
        with Directory(config["root"]) as original:
            check_sidecars(original, database)
            with original.regular(database) as stream, read_legacy_file(stream, captured=False) as live, capture.sqlite() as snapshot:
                compare_sqlite(live, snapshot)
            check_sidecars(original, database)
            rows = read_managed(original, capture.manifest, config.get("managed_prefix", ""), check_links=False,
                                live_source=profile.get("action") != "rehearse")
            require(exact(sha(canonical(sorted(rows))), material["managed"]),
                    "protected capture managed files differ from the preserved store")
        return material


def capture_material(profile):
    with open_capture(profile["capture"], profile["fence"], profile["fence_sha256"]) as capture:
        return capture.material(check_links=False)


def check_managed_projection(profile, manifest):
    if not managed_refusals(managed_at(profile["bundle"], manifest)).total:
        return
    # A captured reference can be private and only staged. Check its original
    # scope before reporting a destination column limit for a projected object.
    with open_capture(profile["capture"], profile["fence"], profile["fence_sha256"]) as capture:
        bundle = Bundle.load(profile["bundle"], capture, profile["manifest_sha256"], FAMILIES)
        with capture.sqlite() as source:
            audit = source_references(bundle, source, profile["preserved"])
    managed_refusals(managed_rows(bundle), audit.private_refs).finish()


def receipt_identity(profile, *, run=None, build=None):
    if build is None:
        root = Path(__file__).resolve().parent
        inputs = [(path.name, sha(path.read_bytes())) for path in sorted([*root.glob("*.py"), root / "schema_definitions.json", root / "destination-types.txt"])]
        inputs.extend((name, sha((EXPORT_REGISTRY / name).read_bytes()))
                      for name in ("fields.txt", "event-kinds.txt", "backup-fields.txt", "dynamic-fields.txt"))
        inputs.append((LIMIT_TABLE.name, sha(LIMIT_TABLE.read_bytes())))
        inputs.append((REDACTION_FILE.name, sha(REDACTION_FILE.read_bytes())))
        build = sha(canonical(inputs))
    keys = ("destination", "manifest_sha256", "fence_sha256")
    return {"run_id": run or str(uuid4()), "verifier_build": build,
            "input_sha256": sha(canonical({key: profile.get(key) for key in keys}))}


def registered_identity(identity, observed):
    run = uuid_text(observed["run_id"])
    require(UUID(run).version == 4 and exact(observed["verifier_build"], identity["verifier_build"]),
            "target verification identity differs")
    return identity | {"run_id": run, "binding": observed["binding"]}


def verify(profile, *, source_only=False, identity=None, preflight=False):
    identity = identity or receipt_identity(profile)
    require(source_only or "binding" in identity, "target verification registration is required")
    projection_refusals = Refusals() if source_only and preflight else None
    with open_capture(profile["capture"], profile["fence"], profile["fence_sha256"]) as capture:
        with capture.sqlite() as source, source_diagnostics(source):
            bundle = Bundle.load(profile["bundle"], capture, profile["manifest_sha256"], FAMILIES)
            audit = source_references(bundle, source, profile.get("preserved"))
            managed_refusals(managed_rows(bundle), audit.private_refs).finish()
            material = capture.material(defer_database=True, missing_files=audit.missing_files)
            if source_only:
                families = (verify_source_projection(profile, bundle, source, audit.private_refs, projection_refusals)
                            if projection_refusals is not None else bundle.verify_rows(source))
                result = {"format": "checklist-move-verification-v1", "status": "source_verified",
                          "source": material, "families": families, "manifest_sha256": bundle.manifest_sha,
                          "identity": identity}
            else:
                observed = verify_target(profile, bundle, source, identity, audit.private_refs)
                result = finish(profile, bundle, material, observed, identity)
        if projection_refusals is not None:
            projection_refusals.finish()
        with Directory(bundle.root) as root:
            require(root.json("manifest.json", LIMITS["manifest_bytes"])[1] == bundle.manifest_sha, "export manifest changed")
        require(exact(capture.material(missing_files=audit.missing_files), material), "protected capture bytes changed during verification")
        return result


@contextmanager
def source_diagnostics(source):
    # Valid source is screened as its streams are projected. A malformed key
    # or managed scope may make its stream unmatchable. On refusal, inspect all
    # source rows to report every affected field, including omitted rows.
    try:
        yield
    except (Refusal, sqlite3.Error, ValueError, OverflowError):
        scan_source(source).finish()
        raise


def source_epics(source):
    return (ident for ident, data in source.execute("SELECT id,data FROM records WHERE type='group'")
            if decode(data).get("kind") == "epic")


def verify_source_projection(profile, bundle, source, private_refs, refusals):
    # Object identities need a namespace to derive typed edges. This value is
    # local to the expectation ledger and never becomes a destination identity.
    namespace = profile.get("destination", {}).get("incarnation", str(UUID(int=0)))
    with tempfile.TemporaryDirectory(dir=profile["scratch"]) as temp:
        with closing(Ledger(Path(temp) / "expectations.sqlite", bundle, namespace,
                            source_epics(source), private_refs, refusals=refusals)) as ledger:
            families = bundle.verify_rows(source, ledger=ledger)
            ledger.complete()
            application_frames(refusals, ledger.db)
            return families


def verify_target(profile, bundle, source, identity, private_refs):
    destination = profile["destination"]
    with tempfile.TemporaryDirectory(dir=profile["scratch"]) as temp:
        ledger = Ledger(Path(temp) / "expectations.sqlite", bundle, destination["incarnation"],
                        source_epics(source), private_refs)
        with closing(ledger), postgres() as target:
            verify_schema(target, ledger.tables)
            schema = verify_definitions(target, VIEW_READS, profile.get("schema_acl_sha256"))
            journal = verify_journal(target, bundle, destination)
            require(journal["verification_run"] == identity["run_id"]
                    and journal["verifier_build"] == identity["verifier_build"]
                    and verification_binding(journal) == identity["binding"], "verification run or namespace changed")
            verify_no_measurement_checkpoints(target)
            families = bundle.verify_rows(source, target, ledger)
            ledger.complete()
            projected, reference_proof = ledger.verify(target)
            application = verify_application(target, ledger)
            pulse("target-proof-phases", "checks", every=1)
            authority = verify_authority(target, ledger.max_source_order, ledger.generated_orders)
            payloads = verify_payloads(target, ledger.payload_ids)
            pulse("target-proof-phases", "checks", every=1)
            garage = Garage(destination, 60)
            objects = verify_garage(target, garage, bundle, journal, ledger)
            graph = database_graph(target, schema, reference_proof) if profile.get("action") == "cutover" else None
    return {"journal": journal, "families": families, "application_families": projected,
            "objects": objects, "payloads": payloads, "authority": authority, "application": application,
            "schema_sha256": schema, "database_graph_sha256": graph,
            "garage_storage": profile.get("garage_storage")}


def database_graph(db, schema, reference_proof=None):
    """Hash actual SQL rows and sequence state without repeating source verification."""
    graph = hashlib.sha256()
    graph.update(canonical(schema) + b"\n")
    for name, (kind, _, _) in sorted(schema_relations(db).items()):
        if name == "epic_incoming_refs":
            proof = reference_proof if reference_proof is not None else read_reference_proof(db)
            graph.update(canonical([name, kind, proof]) + b"\n")
            continue
        if name in COMPACT_REFERENCE_TABLES:
            if name == "epic_ref_sources":
                graph.update(canonical([name, kind, read_compact_reference_proof(db)]) + b"\n")
            continue
        table = "checklist." + identifier(name)
        if kind in {"r", "p", "m"}:
            row = f"(to_jsonb(r) || {SESSION_PROOF_JSON})" if name == "sessions" else "row_to_json(r)"
            query = (f"SELECT to_jsonb(encode(sha256(convert_to({row}::text,'UTF8')),'hex')) "
                     f"FROM ONLY {table} r ORDER BY 1")
        elif kind == "S":
            query = f"SELECT jsonb_build_array(last_value,is_called) FROM {table}"
        else:
            continue
        graph.update(canonical([name, kind]) + b"\n")
        for value in db.rows(query):
            graph.update(canonical(value) + b"\n")
    return graph.hexdigest()


def require_current_graph(profile, verified):
    with postgres() as db:
        schema = verify_definitions(db, VIEW_READS, profile["schema_acl_sha256"])
        require(exact(database_graph(db, schema), verified), "destination graph changed since verification")
        return read_replay(db)


def finish(profile, bundle, source, observed, identity):
    journal = observed["journal"]
    destination = profile["destination"]
    object_graph = {field: value for field, value in observed["objects"].items() if field != "s3_retries"}
    identity |= {"namespace_sha256": journal["namespace_sha256"]}
    graph = sha(canonical(observed | {"objects": object_graph, "identity": identity}))
    manifest = bundle.manifest
    statement = {"destination": destination_statement(destination), "source_incarnation": journal["source_incarnation"],
                 "source_fence": journal["source_fence"], "source_snapshot": octets(manifest["source_snapshot_id"]),
                 "source_fence_digest": octets(bundle.capture.fence_sha), "manifest_digest": octets(bundle.manifest_sha),
                 "projected_digest": octets(identity["binding"]), "target_graph_digest": octets(graph),
                 "discrepancies": 0}
    proof = {"statement": statement}
    if profile.get("verifier_key"):
        message = canonical(["checklist-private-move-v1", "independent-verification", statement])
        proof["signature"] = list(sign_p256(profile["verifier_key"], message))
    return {"format": "checklist-move-verification-v1", "status": "verified", "source": source,
            "manifest_sha256": bundle.manifest_sha, "target_graph_sha256": graph,
            "target": observed, "promotion_proof": proof, "identity": identity}


def verification_binding(journal):
    return sha(canonical(["checklist-move-verification-binding-v1", octets(journal["projected"]),
                          octets(journal["namespace_sha256"]), journal["verification_run"],
                          octets(journal["verifier_build"])]))


def octets(value):
    return list(bytes.fromhex(value))


def sign_p256(key, message):
    process = subprocess.run(["openssl", "dgst", "-sha256", "-sign", key], input=message,
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=10)
    require(process.returncode == 0, "verification signing failed")
    return fixed_p256(process.stdout)


def fixed_p256(der):
    require(len(der) >= 8 and der[0] == 48 and der[1] == len(der) - 2, "invalid ECDSA signature sequence")
    result = bytearray()
    rest = der[2:]
    for _ in range(2):
        require(len(rest) >= 3 and rest[0] == 2 and 1 <= rest[1] <= 33, "invalid ECDSA integer")
        count = rest[1]
        value = rest[2:2+count]
        require(len(value) == count and value[0] < 128
                and (count < 33 or value[0] == 0)
                and (count == 1 or value[0] != 0 or value[1] >= 128), "invalid P-256 integer")
        result.extend(value[-32:].rjust(32, b"\0"))
        rest = rest[2+count:]
    require(not rest, "unexpected ECDSA signature data")
    return result
