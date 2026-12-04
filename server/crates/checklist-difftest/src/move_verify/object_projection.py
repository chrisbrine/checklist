"""Derive media and cleanup edges from the sealed source's typed lineage."""

from collections import defaultdict
from itertools import chain

from evidence import exact, canonical, decode, require
from record_contract import wire_integer


ACTIVE_MEDIA = {"media_candidate", "media_intake_row", "media_item_target"}
MEDIA = ACTIVE_MEDIA | {"media_intake", "media_owner_decision", "media_round_manifest"}


def members(value):
    return (item for item in value if isinstance(item, dict)) if isinstance(value, list) else ()


class ObjectProjection:
    def __init__(self, db, links):
        self.db = db
        self.references = defaultdict(list)
        for link in links.values():
            self.references[link[1], link[4], link[5]].append(link)
        self.extra_edges = {}
        db.execute("""CREATE TABLE media_sources (
            family TEXT, id TEXT, project TEXT, revision INTEGER, body TEXT,
            PRIMARY KEY(family,id)) WITHOUT ROWID""")

    def observe(self, family, project, ident, revision, body):
        if family in MEDIA:
            self.db.execute("INSERT INTO media_sources VALUES (?,?,?,?,?)",
                            (family, ident, project, revision, canonical(body).decode()))
        elif family == "manifest":
            self.manifest_artifacts(project, ident, body)
        elif family == "request":
            self.request_artifacts(project, ident, body)

    def historical_artifacts(self, family, ident, project, ticket, artifacts):
        if ticket is None:
            return
        for attachment, digest in artifacts:
            for link in self.references.get((project, "attachment", attachment), ()):
                if link[6] == "original" and link[2] == ticket and link[8] == digest:
                    self.extra_edges[link[0], family, ident, "original"] = [False, project, ticket]

    def manifest_artifacts(self, project, ident, body):
        evidence = body.get("evidence")
        if not isinstance(evidence, dict):
            return
        artifacts = [(a.get("artifact_id"), a.get("sha256")) for a in members(evidence.get("artifact_refs"))]
        artifacts.extend((a.get("attachment_id"), a.get("sha256"))
                         for choice in members(evidence.get("acceptance_evidence"))
                         for a in members(choice.get("evidence_refs"))
                         if a.get("kind") in {"attachment", "check_runner_report"})
        self.historical_artifacts("manifest", ident, project, body.get("task_id"), artifacts)

    def request_artifacts(self, project, ident, body):
        ticket = body.get("task_id")
        digest = body.get("target_sha256")
        target = (body.get("target_attachment_id"), digest if digest is not None else body.get("target_digest"))
        self.historical_artifacts("request", ident, project, ticket, [target])
        for response in members(body.get("responses")):
            files = (a for file in members(response.get("files")) if file.get("mode") == "managed"
                     for a in members(file.get("artifact_refs")))
            artifacts = ((a.get("artifact_id"), a.get("sha256"))
                         for a in chain(files, members(response.get("inspected_images"))))
            self.historical_artifacts("request_response", response["id"], project, ticket, artifacts)

    def load(self, family, project, ident):
        found = self.db.execute("SELECT project,revision,body FROM media_sources WHERE family=? AND id=?",
                                (family, ident)).fetchone()
        require(found is not None and found[0] == project, "unproved scoped media source")
        return found[1], decode(found[2])

    def finish(self):
        for family, source, project, _rev, raw in self.db.execute("SELECT * FROM media_sources"):
            require(project is not None, "media record lacks a scoped project")
            for object_id, ticket in self.media(family, source, project, decode(raw)):
                self.extra_edges[object_id, family, source, "original"] = [family in ACTIVE_MEDIA, project, ticket]

    def slot(self, project, slot):
        if (attachment := slot.get("attachment_id")) is None:
            return set()
        require(isinstance(slot.get("sha256"), str) and slot.get("size") is not None, "media slot proof is missing")
        return {(link[0], link[2]) for link in self.references.get((project, "attachment", attachment), ())
                if link[6] == "original" and link[8] == slot["sha256"] and wire_integer(link[7]) == wire_integer(slot["size"])}

    def slots(self, project, candidate):
        return set().union(*(self.slot(project, slot) for slot in candidate.get("slots") or []))

    def candidate(self, project, ident, item):
        _, candidate = self.load("media_candidate", project, ident)
        require(candidate.get("item_id") == item, "media candidate belongs to another item")
        return candidate

    def target(self, project, target):
        return set().union(*(self.slots(project, self.candidate(project, ident, target.get("item_id")))
                             for ident in target.get("candidate_ids") or []))

    def observed_target(self, project, witness):
        revision, target = self.load("media_item_target", project, witness["target_id"])
        require(target.get("item_id") == witness.get("item_id"), "media target belongs to another item")
        if witness.get("target_revision") is not None:
            require(exact(wire_integer(witness["target_revision"]), revision), "media target revision differs")
        if witness.get("review_basis_signature") is not None:
            require(exact(witness["review_basis_signature"], target.get("review_basis_signature")), "media target basis differs")
        if witness.get("candidate_ids") is not None:
            require(exact(witness["candidate_ids"], target.get("candidate_ids")), "media target candidates differ")
        return self.target(project, target)

    def intake_row(self, project, row):
        if row.get("capture_state") != "committed" or row.get("media_kind") == "text":
            return set()
        candidate = self.candidate(project, row.get("candidate_id"), row.get("item_id"))
        slots = [slot for slot in candidate.get("slots") or [] if slot.get("slot_id") == row.get("slot_id")]
        require(len(slots) == 1, "media intake slot is missing or ambiguous")
        slot = slots[0]
        require(isinstance(slot.get("attachment_id"), str) and slot.get("sha256") == row.get("sha256")
                and wire_integer(slot["size"]) == wire_integer(row["size"]), "media intake slot proof differs")
        return self.slot(project, slot)

    def intake(self, project, source, body):
        objects = set()
        for ident in body.get("row_ids") or []:
            _, row = self.load("media_intake_row", project, ident)
            require(any(ref.get("type") == "media_intake" and ref.get("id") == source
                        for ref in row.get("record_references") or []), "media intake row owner differs")
            objects.update(self.intake_row(project, row))
        return objects

    def media(self, family, source, project, body):
        if family == "media_candidate":
            return self.slots(project, body)
        if family == "media_intake_row":
            return self.intake_row(project, body)
        if family == "media_item_target":
            return self.target(project, body)
        if family == "media_intake":
            return self.intake(project, source, body)
        if family == "media_owner_decision":
            return self.observed_target(project, body) if body.get("target_id") is not None else set()
        return set().union(*(self.observed_target(project, member) for member in body.get("items") or []))

    def cleanup_matches(self, job, section, descriptor):
        owners = descriptor.get("owner_ids") or []
        representation = descriptor.get("representation")
        for owner in set(owners) | {descriptor.get("attachment_id")}:
            for link in self.references.get((job["project_id"], "attachment", owner), ()):
                if ((owner in owners and link[6] == representation)
                    or (owner == descriptor.get("attachment_id") and link[6] == (representation or "original"))):
                    yield link
        if representation == "original":
            job_owners = set(owners)
            if job["kind"] == "attachment_import" and section == "objects":
                job_owners.add(job["id"])
            for owner in job_owners:
                yield from self.references.get((job["project_id"], "storage_job", owner), ())
        if representation == "source_capture":
            path = descriptor.get("relative_path") or ""
            for owner in owners:
                for family in ("source_capture", "manifest"):
                    for link in self.references.get((job["project_id"], family, owner), ()):
                        _, sep, name = link[6].partition(":")
                        if sep and path.endswith("/" + name):
                            yield link

    def cleanup(self, job, section, body, size, revisions):
        if size is None or body.get("sha256") is None:
            return None
        ticket = body.get("task_id") or job.get("task_id")
        revision = body.get("attachment_revision")
        matches = {link[0] for link in self.cleanup_matches(job, section, body)
                   if (ticket is None or link[2] == ticket) and wire_integer(link[7]) == wire_integer(size) and link[8] == body["sha256"]
                   and (revision is None or revisions[link[1], link[4], link[5]] == wire_integer(revision))}
        return next(iter(matches)) if len(matches) == 1 else None
