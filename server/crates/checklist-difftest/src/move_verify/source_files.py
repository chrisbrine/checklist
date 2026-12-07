"""Check managed file authorities from the captured SQLite rows."""

from inventory_streams import inventory_index, managed_rows
from dataclasses import dataclass, field
import os

from bundle import inventory_key
from capture import descriptors
from evidence import Directory, canonical, decode, exact, parts, require, sha
from move_progress import pulse
from record_contract import time, wire_integer


LOSSES = {"managed_file_loss", "evidence_cleaned"}


@dataclass
class SourceAudit:
    missing_files: dict = field(default_factory=dict)
    private_refs: set = field(default_factory=set)


class SourceFiles:
    def __init__(self, db, bundle, preserved, entries):
        self.db = db
        self.preserved = preserved
        self.root = (preserved.get("source_root", preserved["root"]) if preserved is not None
                     else bundle.capture.manifest.get("sourceRoot"))
        self.removals = None
        self.audit = SourceAudit()
        protocol = bundle.capture.manifest.get("managedLossProtocol")
        require(protocol is None or exact(protocol, 1), "unknown managed loss protocol")
        self.permit_legacy_absence = protocol is None
        self.entries = entries
        entries.execute("CREATE TABLE entries (key BLOB PRIMARY KEY, body BLOB) WITHOUT ROWID")
        for item in managed_rows(bundle):
            result = entries.execute("INSERT OR IGNORE INTO entries VALUES (?,?)",
                                     (canonical(inventory_key(item)), canonical(item)))
            require(result.rowcount == 1, "duplicate managed source authority")
        self.descriptors = {row["descriptor"]["relativePath"]: row["descriptor"]
                            for row in descriptors(bundle.capture.manifest)}
        raw = db.execute("SELECT value FROM metadata WHERE key='managed-capture-paths-v3'").fetchone()
        self.bindings = {}
        if raw:
            for row in decode(raw[0]):
                require(set(row) == {"stored", "relative"} and row["stored"] not in self.bindings,
                        "invalid captured path binding")
                require(row["relative"].startswith("source-captures/"), "invalid captured path namespace")
                parts(row["relative"])
                self.bindings[row["stored"]] = row["relative"]

    def path(self, stored, namespace):
        require(isinstance(stored, str) and stored, "managed SQLite locator is missing")
        if stored.startswith("/"):
            parts(stored[1:])
            prefix = self.root.rstrip("/") + "/" if self.root else None
            if prefix and stored.startswith(prefix):
                stored = stored[len(prefix):]
            else:
                stored = self.bindings.get(stored)
        if stored is not None:
            parts(stored)
            require(stored.startswith(namespace + "/"), "managed SQLite locator has the wrong namespace")
        return stored

    def check(self, key, scope, *, location=None, facts=None, absent=(), external=False):
        found = self.entries.execute("DELETE FROM entries WHERE key=? RETURNING body", (canonical(key),)).fetchone()
        require(found is not None, f"managed SQLite authority missing: {key[0]}:{key[2]}")
        item = decode(found[0])
        ref = item["source"]
        project, task = scope
        require(exact((ref["project_id"], ref["ticket_id"]), (project, task)), "managed SQLite owner differs")
        if item["state"] == "captured":
            require(facts is not None and location is not None and exact(item["source_locator"], location),
                    f"managed SQLite path differs: {key[0]}:{key[2]}")
            self.check_facts(item, self.descriptors[location], facts or {})
        elif external:
            require(item["state"] == "external_reference", "SQLite external attachment differs")
        else:
            reason = item.get("reason")
            require(reason in absent, f"managed SQLite disposition differs: {key[0]}:{key[2]}")
            if location is not None:
                self.check_absence(key, scope, location, facts or {}, reason)

    def check_absence(self, key, scope, location, facts, reason):
        require(not self.path_present(location), "managed omission hides preserved bytes")
        # Swift preview descriptors have no expected digest or size. A linked import
        # job supplies byte evidence for a retained preview and may record last-known
        # facts in a loss receipt. Those facts never change the absence authority.
        expected = facts
        if (key[0], key[2]) == ("attachment", "preview"):
            expected = {name: value for name, value in facts.items() if name not in {"sha256", "size"}}
        if reason == "managed_file_loss":
            self.verify_recorded_loss(key, scope, location, expected)
        elif reason == "evidence_cleaned":
            self.verify_cleaned(location, expected)
        if reason in LOSSES and "loss_capture_id" in facts:
            target = facts.get("target")
            require(location not in self.audit.missing_files or exact(self.audit.missing_files[location], target),
                    "contradictory settled capture paths")
            self.audit.missing_files[location] = target

    def path_present(self, location):
        if self.preserved is None:
            return location in self.descriptors
        prefix = self.preserved.get("managed_prefix", "")
        with Directory(self.preserved["root"]) as root:
            try:
                with root.parent(prefix + location) as (fd, name):
                    os.stat(name, dir_fd=fd, follow_symlinks=False)
                return True
            except FileNotFoundError:
                return False

    def verify_recorded_loss(self, key, scope, location, facts):
        if "loss_capture_id" in facts:
            ident = facts["loss_capture_id"]
            authority = "source_capture:" + ident
        else:
            ident = key[1]
            authority = ":".join(key)
        size = str(wire_integer(facts["size"])) if "size" in facts else ""
        fields = [authority, location, facts["kind"], facts.get("sha256", ""), size,
                  "1" if facts.get("executable") else "0", facts.get("target", "")]
        lookup = "storage-managed-loss:" + sha("\0".join(fields).encode())
        raw = self.db.execute("SELECT value FROM metadata WHERE key=?", (lookup,)).fetchone()
        require(raw is not None, "SQLite managed loss receipt missing")
        proof = decode(raw[0])
        require(exact((proof["format"], proof["authority"], proof["record_id"], proof["relative_path"],
                       proof.get("project_id"), proof.get("task_id"), proof["kind"], proof["executable"],
                       proof.get("expected_sha256"), proof.get("expected_size"), proof.get("link_target")),
                      (1, authority, ident, location, *scope, facts["kind"], facts.get("executable", False),
                       facts.get("sha256"), wire_integer(size) if size else None, facts.get("target"))),
                "SQLite managed loss receipt differs")

    def verify_cleaned(self, location, facts):
        if self.removals is None:
            self.removals = self.load_removals()
        require(any(exact(item[0], facts["kind"])
                    and (not facts.get("sha256") or exact(item[1], facts["sha256"]))
                    and ("size" not in facts or (item[2] is not None and exact(wire_integer(item[2]), wire_integer(facts["size"]))))
                    for item in self.removals.get(location, [])), "SQLite cleanup proof missing")

    def load_removals(self):
        result = {}
        for key, data in self.db.execute(
                "SELECT key,value FROM metadata WHERE key >= 'ticket-cleanup-removal-fence:' "
                "AND key < 'ticket-cleanup-removal-fence;'"):
            row = decode(data)
            fields = [row["relativePath"], row["kind"], row["sha256"], str(wire_integer(row["size"]))]
            require(key == "ticket-cleanup-removal-fence:" + sha("\0".join(fields).encode()),
                    "SQLite cleanup fence identity differs")
            result.setdefault(fields[0], []).append((fields[1], fields[2], row["size"]))
        for ident, project, data in self.db.execute(
                "SELECT id,project_id,data FROM records WHERE type='storage_job' AND json_extract(data,'$.cause')='done_evidence'"):
            row = decode(data)
            generation = row.get("descriptor_page_generation")
            entries = row["objects"] if generation is None else self.deletion_pages(ident, project, row, generation)
            for entry in entries:
                legacy_absence = (self.permit_legacy_absence and entry.get("state") == "already_missing"
                                  and row.get("cleanup_absence_protocol") is None
                                  and entry.get("absence_without_unlink") is not True)
                if entry.get("state") == "removed" or legacy_absence:
                    result.setdefault(entry["relative_path"], []).append(
                        (entry.get("kind"), entry.get("sha256"), entry.get("size")))
        return result

    @staticmethod
    def check_facts(item, descriptor, facts):
        for name in ("kind", "sha256", "executable"):
            require(name not in facts or exact(facts[name], item[name]), "managed SQLite byte proof differs")
        if "size" in facts:
            require(exact(wire_integer(facts["size"]), wire_integer(item["bytes"])), "managed SQLite byte count differs")
        if "target" in facts:
            require(exact(facts["target"], descriptor.get("linkTarget")), "managed SQLite link target differs")

    def regular(self, key, scope, stored, namespace, facts, absent):
        location = self.path(stored, namespace)
        self.check(key, scope, location=location, facts={"kind": "file", "executable": False} | facts,
                   absent=absent if location else {"outside_store_root"})

    def attachment(self, key, scope, row):
        if row["mode"] == "external_reference":
            self.check((*key, ""), scope, external=True)
            return
        require(row["mode"] == "managed", "unrecognized SQLite attachment mode")
        self.attachment_original(key, scope, row)
        if "preview_path" in row:
            preview = self.path(row["preview_path"], "objects")
            proof = self.preview_proof(key[1], scope[0], row, preview)
            self.regular((*key, "preview"), scope, row["preview_path"], "objects", proof, LOSSES)

    def attachment_original(self, key, scope, row):
        availability = row["availability"]
        original = (*key, "original")
        expected = {name: row[name] for name in ("sha256", "size")} if availability == "available" else None
        loss = row.get("original_loss")
        if loss is not None:
            require(availability == "original_missing" and set(loss) == {"last_known_sha256", "last_known_size", "found_at"}
                    and exact(loss["last_known_sha256"], row["sha256"])
                    and exact(wire_integer(loss["last_known_size"]), wire_integer(row["size"]))
                    and time(loss["found_at"]) is not None, "invalid SQLite attachment loss receipt")
        if expected is not None:
            self.regular(original, scope, row["path"], "objects", expected, LOSSES)
            return
        pending = availability == "original_cleanup_pending"
        if pending:
            require(isinstance(row.get("original_removal_receipt_id"), str) and row["original_removal_receipt_id"],
                    "missing SQLite attachment removal receipt")
        if pending or (loss is not None and "path" in row):
            path = self.path(row["path"], "objects")
            require(path is not None, "retained attachment path is outside the source")
            if self.path_present(path):
                self.regular(original, scope, row["path"], "objects", {name: row[name] for name in ("sha256", "size")}, ())
                self.audit.private_refs.add(original)
                return
        require(availability in {"original_cleaned", "original_cleanup_pending", "original_missing",
                                 "unavailable", "damaged"}, "unknown SQLite attachment availability")
        self.check((*key, ""), scope, absent={availability})

    def preview_proof(self, ident, project, row, path):
        history = row.get("media_capture_history") or {}
        job_id = row.get("storage_job_id") or history.get("import_job_id")
        job = self.db.execute("SELECT data FROM records WHERE type='storage_job' AND id=? AND project_id=?",
                              (job_id, project)).fetchone()
        if job is None or path is None:
            return {}
        value = decode(job[0])
        if value.get("kind") != "attachment_import" or value.get("attachment_id") != ident:
            return {}
        matches = [item for item in value.get("objects", []) if item.get("representation") == "preview"
                   and self.path(item["final"], "objects") == path]
        require(len(matches) <= 1, "duplicate SQLite preview proof")
        return {field: matches[0][field] for field in ("sha256", "size")} if matches else {}

    def capture(self, key, scope, row):
        base = self.path(row["snapshot_path"], "source-captures")
        ident = row["id"]
        project = scope[0]
        require(isinstance(project, str) and exact(row["project_id"], project), "SQLite capture owner differs")
        accepted = {f"source-captures/{project}/{ident}/source",
                    f"source-captures/project-{sha(project.encode())}/{ident}/source"}
        require(base is None or base in accepted, "SQLite capture root differs")
        if base is None:
            self.check((*key, ""), scope, absent={"outside_store_root"})
        for file in row["files"]:
            name = file["path"]
            parts(name)
            authority = (*key, ident + ":" + name)
            if file["kind"] == "deleted":
                self.check(authority, scope, absent={"captured_deleted"})
            elif base is not None:
                facts = {"kind": file["kind"], "sha256": file["sha256"], "loss_capture_id": ident}
                if file["kind"] == "symlink":
                    require(exact(file["sha256"], sha(file["target"].encode())), "SQLite capture link digest differs")
                    facts |= {"target": file["target"], "executable": False}
                else:
                    facts |= {"size": file["size"], "executable": file.get("executable") is True}
                self.check(authority, scope, location=base + "/" + name, facts=facts, absent=LOSSES)

    def import_job(self, key, scope, row):
        state = row["state"]
        owns = isinstance(row.get("attachment_owner_id"), str)
        if owns:
            settled = state in {"committed", "repair_required"} or state == "settled" and "settled_reason" not in row
            if not settled and "objects" in row:
                self.check_media_staging(key, scope, row["objects"])
            return
        if state in {"reserved", "staging", "finalized"}:
            objects = row.get("objects", [])
            if state == "finalized":
                require(sum(item.get("representation") == "original" for item in objects) == 1,
                        "finalized SQLite import requires one original descriptor")
            for item in objects:
                self.check_import_paths(key, scope, item, state)

    def check_import_paths(self, key, scope, item, state):
        for field, namespace in (("stage", "staging/attachment-imports"), ("final", "objects")):
            authority = (*key, field + ":" + item["representation"])
            is_final_original = authority[2] == "final:original"
            required = state == "finalized" and is_final_original
            absent = {"managed_file_loss"} if required else LOSSES | {"pending_not_materialized"}
            require(isinstance(item[field], str) and item[field].startswith(namespace + "/"),
                    "SQLite import object has the wrong relative path")
            self.regular(authority, scope, item[field], namespace, {"sha256": item["sha256"], "size": item["size"]}, absent)
            if is_final_original and not required:
                self.audit.private_refs.add(authority)

    def check_media_staging(self, key, scope, objects):
        self.check((*key, ""), scope, absent={"uncommitted_media_capture_staging_excluded"})
        for item in objects:
            path = self.path(item["final"], "objects")
            require(path is not None, "uncommitted media needs a relative SQLite final path")
            if self.path_present(path):
                facts = {"kind": "file", "executable": False, "sha256": item["sha256"], "size": item["size"]}
                self.check((*key, "uncommitted_recovery:" + item["representation"]), scope, location=path, facts=facts,
                           absent=LOSSES)

    def deletion(self, key, scope, row):
        generation = row.get("descriptor_page_generation")
        if generation is None:
            entries = row["objects"]
        else:
            entries = self.deletion_pages(key[1], scope[0], row, generation)
        for entry in entries:
            if entry.get("state") not in {"pending", "retained"}:
                continue
            path = entry.get("relative_path")
            if entry.get("representation") == "source_build_cache":
                require(self.path(path, "source-build-cache") is not None, "missing SQLite cache path")
                self.check((*key, path), scope, absent={"rebuildable_source_build_cache"})
            elif path and entry.get("sha256") is not None and entry.get("size") is not None:
                parts(path)
                require(path.startswith(("objects/", "source-captures/")), "invalid SQLite deletion path")
                self.check_pending_deletion(key, scope, path, entry)

    def check_pending_deletion(self, key, scope, path, entry):
        if not self.path_present(path):
            self.check((*key, path), scope, location=path, absent={"deletion_object_absent"})
            return
        facts = {"kind": entry["kind"], "sha256": entry["sha256"], "executable": entry.get("executable") is True}
        if entry["kind"] == "symlink":
            facts["target"] = entry["link_target"]
        else:
            facts["size"] = entry["size"]
        self.check((*key, "pending_deletion", path), scope, location=path, facts=facts)

    def deletion_pages(self, ident, project, row, generation):
        offset, count = 0, wire_integer(row["descriptor_count"])
        while offset < count:
            page_id = f"{row['descriptor_page_prefix']}{offset:016x}"
            match = self.db.execute("SELECT data FROM records WHERE type='storage_job' AND id=? AND project_id IS ?",
                                    (page_id, project)).fetchone()
            require(match is not None, "missing SQLite deletion descriptor page")
            page = decode(match[0])
            objects = page["objects"]
            require(exact((page["page_parent"], page["page_generation"], wire_integer(page["page_offset"])),
                          (ident, generation, offset)) and objects, "SQLite deletion descriptor scope differs")
            yield from objects
            offset += len(objects)
        require(offset == count, "SQLite deletion descriptor count differs")


def source_references(bundle, db, preserved=None):
    with inventory_index(bundle.root) as entries:
        return check_source_references(SourceFiles(db, bundle, preserved, entries), db)


def check_source_references(inventory, db):
    sql = """SELECT type,id,project_id,data FROM records
             WHERE type IN ('attachment','project','source_execution','source_capture','manifest','storage_job')"""
    for family, ident, project, data in db.execute(sql):
        row = decode(data)
        scope = project, row.get("task_id") if row.get("cause") != "media_round_delete" else None
        key = family, ident
        if family == "attachment":
            inventory.attachment(key, scope, row)
        elif family == "project" and ("icon_path" in row or "icon_asset" in row):
            inventory.regular((*key, "icon"), scope, row["icon_path"], "icons", {"sha256": row["icon_asset"]["sha256"]}, LOSSES)
        elif family == "source_execution":
            if "output_path" not in row:
                inventory.check((*key, ""), scope, absent={"output_not_recorded"})
            else:
                inventory.regular((*key, "output"), scope, row["output_path"], "source-executions",
                                  {"sha256": row["output_sha256"]}, LOSSES)
        elif family == "source_capture":
            inventory.capture(key, scope, row)
        elif family == "manifest" and "source_capture" in (row.get("evidence") or {}):
            inventory.capture(key, scope, row["evidence"]["source_capture"])
        elif family == "storage_job" and row.get("kind") == "attachment_import":
            inventory.import_job(key, scope, row)
        elif family == "storage_job" and row.get("kind") == "ticket_object_delete" and row.get("cause") != "descriptor_page":
            inventory.deletion(key, scope, row)
        pulse("managed-source-references", "rows")
    for ident, data in db.execute("SELECT key,value FROM metadata WHERE key >= 'backup-historical-catalog:' AND key < 'backup-historical-catalog;'"):
        row = decode(data)
        inventory.regular(("metadata", ident, "historical_catalog"), (None, None), row["path"], "objects/backup-catalogs",
                          {"sha256": row["sha256"], "size": row["size"]}, LOSSES)
    require(inventory.entries.execute("SELECT NOT EXISTS(SELECT 1 FROM entries)").fetchone()[0],
            "managed inventory contains an unmatched SQLite association")
    return inventory.audit
