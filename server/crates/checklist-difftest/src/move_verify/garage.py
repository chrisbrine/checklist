"""Check the exact move namespace, scoped object rows, and bytes in Garage."""

import hashlib
from urllib.parse import urlsplit
from uuid import UUID

from evidence import canonical, exact, digest_file, require, sha
from postgres import JOURNAL_SQL, import_prefix, postgres
from record_contract import time, wire_integer


PRIVATE_STORAGE = {"pending_deletion", "stage:original", "stage:preview", "final:preview",
                   "uncommitted_recovery:original", "uncommitted_recovery:preview"}


def probe_key(nonce):
    return "system/move-preflight/" + nonce


def expected_objects(bundle, incarnation, private_refs=()):
    prefix = import_prefix(bundle, incarnation)
    blobs = {prefix + item["sha256"]: (item["bytes"], item["sha256"])
             for path, item in bundle.files.items() if path.startswith("managed/")}
    links = {}
    for entry in bundle.manifest["managed_inventory"]:
        source = entry["source"]
        family = source["family"]
        if entry["state"] != "captured" or family == "metadata":
            continue
        project, ticket = source["project_id"], source["ticket_id"]
        representation = source["representation"]
        if (family, source["source_ref"], representation) in private_refs or (
                family == "storage_job" and representation in PRIVATE_STORAGE):
            continue
        destination = {
            "attachment": ("attachment", representation), "project": ("project_icon", "icon"),
            "source_execution": ("source_execution", "output"), "source_capture": ("source_capture", "file"),
            "manifest": ("source_capture", "manifest-file"), "storage_job": ("attachment", "original"),
        }.get(family)
        require(destination is not None and (family != "storage_job" or representation == "final:original")
                and (family != "attachment" or representation in {"original", "preview"}),
                "unmapped managed object representation")
        kind, name = destination
        require(type(project) is str and project, "captured object has no scoped project")
        identifier = str(UUID(hex=sha(canonical(["checklist-move-attachment-v1", incarnation, source]))[:32]))
        scope = f"projects/{project}/tickets/{ticket}" if ticket else f"projects/{project}/shared"
        key = f"{scope}/{kind}/{identifier}/v1/{name}"
        require(key not in blobs, "duplicate destination object")
        blobs[key] = entry["bytes"], entry["sha256"]
        links[key] = [identifier, project, ticket, kind, family, source["source_ref"], representation,
                      entry["bytes"], entry["sha256"], name]
    return blobs, links


def check_finalized_original(link, data):
    originals = [item for item in data.get("objects") or [] if item.get("representation") == "original"]
    require(data.get("kind") == "attachment_import" and data.get("state") == "finalized"
            and data.get("attachment_owner_id") is None and len(originals) == 1, "unproved finalized original")
    original = originals[0]
    require(exact(wire_integer(original.get("size")), wire_integer(link[7])) and original.get("sha256") == link[8],
            "finalized original digest or size differs")


def verify_objects(db, bucket, links, ledger):
    actual = {}
    for key, row in db.rows("""
        SELECT json_build_array(o.object_key,json_build_array(o.id,o.project_id,o.ticket_id,o.kind,
                 o.size::text,encode(o.sha256,'hex'),o.display_name,o.bucket,o.object_version,o.object_series_id,
                 o.state,o.revision,o.hold,o.retain_until,o.created_at,o.updated_at,o.bucket_role,
                 o.provider_version,o.trash_key,o.trash_provider_version,o.trashed_at,o.trash_expires_at))
        FROM checklist.objects o
    """):
        require(key not in actual, "duplicate scoped object key")
        for index in (13, 14, 15):
            row[index] = time(row[index])
        actual[key] = row
    captured = time(ledger.bundle.manifest["captured_at"])
    expected = {}
    for key, link in links.items():
        ident, project, ticket, kind, family, source, _, size, digest, name = link
        expected[key] = [ident, project, ticket, kind, size, digest, name, bucket, 1, ident, "available",
                         ledger.object_sources[(project, family, source)], ident in ledger.held_objects,
                         ledger.object_retention(project, ticket), captured, captured, "managed",
                         None, None, None, None, None]
    require(exact(actual, expected), "scoped object, hold or retention differs")
    return actual


def verify_references(db, links, ledger):
    actual = {}
    captured = time(ledger.bundle.manifest["captured_at"])
    for edge, scope, linked_at in db.rows("""
        SELECT json_build_array(json_build_array(object_id,ref_kind,ref_id,representation),
                                json_build_array(active,project_id,ticket_id),linked_at)
        FROM checklist.object_references
    """):
        key = tuple(edge)
        require(key not in actual, "duplicate object reference")
        actual[key] = [*scope, time(linked_at)]
    primary = {(ident, family, source, rep): [True, project, ticket]
               for ident, project, ticket, _, family, source, rep, *_ in links.values()}
    expected = {edge: [*scope, captured] for edge, scope in
                (primary | ledger.object_projection.extra_edges).items()}
    require(exact(sorted(actual.items()), sorted(expected.items())), "scoped object references differ")
    return actual


def object_journal(db):
    return dict(db.rows(
        """SELECT json_build_array(object_key,json_build_array(bytes::text,encode(digest,'hex'),verified,upload_id IS NULL))
           FROM checklist.move_import_objects"""
    ))


def verify_object_rows(db, bucket, blobs, links, ledger):
    require(exact(object_journal(db), {key: [*proof, True, True] for key, proof in blobs.items()}), "object journal differs")
    objects = verify_objects(db, bucket, links, ledger)
    references = verify_references(db, links, ledger)
    return len(references), sha(canonical([sorted(objects.items()), sorted(references.items())]))


class Garage:
    def __init__(self, destination, timeout, *, client=None):
        endpoint = urlsplit(destination["endpoint"])
        require(endpoint.scheme in ("http", "https") and endpoint.hostname and not endpoint.username
                and not endpoint.password and not endpoint.path.strip("/") and not endpoint.query and not endpoint.fragment,
                "invalid Garage endpoint")
        require(endpoint.scheme == "https" or endpoint.hostname in {"localhost", "127.0.0.1", "::1"},
                "use TLS for a non-loopback Garage endpoint")
        self.bucket = destination["bucket"]
        self.client = client
        self.client_error = ()
        self.transient_errors = ()
        self.access_key = None
        self.retries = 0
        if client is None:
            self.connect(destination, timeout)

    def connect(self, destination, timeout):
        import boto3
        from botocore.config import Config
        from botocore.exceptions import ClientError, ConnectionError, HTTPClientError

        self.client_error = (ClientError,)
        self.transient_errors = (ConnectionError, HTTPClientError)
        session = boto3.Session()
        credentials = session.get_credentials()
        require(credentials is not None, "Garage move credentials are unavailable")
        self.access_key = credentials.get_frozen_credentials().access_key
        self.client = session.client("s3", endpoint_url=destination["endpoint"], region_name=destination["region"],
                                     config=Config(signature_version="s3v4", connect_timeout=min(10, timeout),
                                                   read_timeout=timeout, retries={"total_max_attempts": 1},
                                                   s3={"addressing_style": "path"}))

    def verify_provisioned(self, nonce, mover_key):
        require(exact(self.access_key, mover_key), "Garage data plane does not use the audited mover key")
        key = probe_key(nonce)
        self.require_inventory((key,))
        self.verify(key, (str(len(nonce)), sha(nonce.encode())))
        self.client.delete_object(Bucket=self.bucket, Key=key)
        self.require_empty()

    def require_empty(self):
        self.require_inventory(())

    def require_inventory(self, expected):
        remaining = set(expected)
        pages = self.client.get_paginator("list_objects_v2")
        for page in pages.paginate(Bucket=self.bucket):
            for item in page.get("Contents", ()):
                key = item["Key"]
                require(key in remaining, "unexpected or duplicate Garage object")
                remaining.remove(key)
        require(not remaining, "journaled Garage object is missing")
        uploads = self.client.list_multipart_uploads(Bucket=self.bucket, MaxUploads=1)
        require(not uploads.get("Uploads") and uploads.get("IsTruncated") is False,
                "Garage bucket has unfinished uploads")

    def verify(self, key, proof):
        from contextlib import closing
        size, expected = wire_integer(proof[0]), proof[1]
        for attempt in range(3):
            try:
                response = self.client.get_object(Bucket=self.bucket, Key=key)
                with closing(response["Body"]) as stream:
                    require(exact(response["ContentLength"], size), "Garage Content-Length differs")
                    require(exact(digest_file(stream, size), (size, expected)), "Garage object bytes differ")
                return
            except self.client_error as exc:
                status = exc.response["ResponseMetadata"]["HTTPStatusCode"]
                require(status in (429, 500, 502, 503, 504), "Garage refused exact object GET")
            except self.transient_errors:
                pass
            if attempt < 2:
                self.retries += 1
        require(False, "Garage GET retries exhausted")


def verify_garage(db, garage, bundle, journal, ledger):
    incarnation = journal["incarnation"]
    blobs, links = expected_objects(bundle, incarnation, ledger.private_refs)
    references, digest = verify_object_rows(db, journal["bucket"], blobs, links, ledger)
    namespace = import_prefix(bundle, incarnation) + "namespace"
    measured = verify_contents(garage, blobs, namespace, journal["namespace_sha256"])
    return {"objects": len(blobs), "references": references, "sha256": measured,
            "ownership_sha256": digest, "bytes": str(sum(wire_integer(proof[0]) for proof in blobs.values())),
            "largest_object": str(max((wire_integer(proof[0]) for proof in blobs.values()), default=0)),
            "s3_retries": garage.retries}


def verify_contents(garage, blobs, namespace, namespace_digest):
    garage.require_inventory(blobs.keys() | {namespace})
    garage.verify(namespace, ("16", namespace_digest))
    measured = hashlib.sha256()
    for key, proof in sorted(blobs.items()):
        garage.verify(key, proof)
        measured.update(canonical([key, proof]) + b"\n")
    return measured.hexdigest()


def verify_completed_objects(destination, receipt):
    target = receipt["target"]
    fields = ("server", "incarnation", "target_incarnation", "promotion_incarnation", "build", "bucket",
              "manifest_sha256", "namespace_verified", "namespace_sha256", "object_namespace")
    with postgres() as db:
        journal = db.one(JOURNAL_SQL)
        require(exact([journal[name] for name in fields], [target["journal"][name] for name in fields])
                and journal["mode"] == "writable" and journal["promoted"] is True,
                "completed cutover points to another database or namespace")
        recorded = object_journal(db)
    blobs = {}
    for key, (size, digest, verified, complete) in recorded.items():
        require(verified is True and complete is True, "completed cutover has an unproved object row")
        blobs[key] = size, digest
    require(exact(len(blobs), target["objects"]["objects"]), "completed object count differs")
    namespace = f"system/imports/{journal['incarnation']}/{journal['manifest_sha256']}/namespace"
    digest = verify_contents(Garage(destination, 60), blobs, namespace, journal["namespace_sha256"])
    require(exact(digest, target["objects"]["sha256"]), "completed object proof differs")
