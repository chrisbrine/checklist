"""Compare the complete Epic-reference set per scoped source."""

import hashlib
import zlib

from evidence import canonical, decode, exact, require, sha


REFERENCE_PROOFS = """
SELECT json_build_array(source_kind,source_id,source_project_id,count(*),
  encode(sha256(convert_to(string_agg(encode(convert_to(target,'UTF8'),'hex'),
      ',' ORDER BY target COLLATE "C"),'UTF8')),'hex'))
FROM checklist.epic_incoming_refs
GROUP BY source_project_id,source_kind,source_id
ORDER BY source_project_id,source_kind,source_id
"""

# CL-769: the compact L3 layout that the same trigger and the importer dual write. A
# source's edge set is its shape's keys plus its edge rows, read as the same proof rows.
COMPACT_REFERENCE_PROOFS = """
WITH edges AS (
  SELECT s.source_kind,s.source_id,s.source_project_id,t.target FROM checklist.epic_ref_edges e
  JOIN checklist.epic_ref_sources s ON s.id=e.source JOIN checklist.epic_ref_targets t ON t.id=e.target
  UNION ALL
  SELECT s.source_kind,s.source_id,s.source_project_id,t.target FROM checklist.epic_ref_sources s
  JOIN checklist.epic_ref_shape_keys k ON k.shape=s.shape JOIN checklist.epic_ref_targets t ON t.id=k.target)
SELECT json_build_array(source_kind,source_id,source_project_id,count(*),
  encode(sha256(convert_to(string_agg(encode(convert_to(target,'UTF8'),'hex'),
      ',' ORDER BY target COLLATE "C"),'UTF8')),'hex'))
FROM edges
GROUP BY source_project_id,source_kind,source_id
ORDER BY source_project_id,source_kind,source_id
"""
COMPACT_REFERENCE_TABLES = frozenset("""
epic_ref_edges epic_ref_shape_keys epic_ref_shapes epic_ref_sources epic_ref_targets
""".split())

# Families the importer stores in `storage_jobs`, which the structural index leaves out.
# Import walks each whole body for Epic IDs, so an oversized one records no unproven row.
STORAGE_JOB_FAMILIES = {"storage_job", "cleanup_job"}
# Lifecycle columns masked to null by maintain_epic_reference_row() (CL-693 / 070220).
EPIC_TRIGGER_MASKED = {
    "objects": ("retain_until",),
}


def epic_row_doc_sql(table):
    masked = EPIC_TRIGGER_MASKED.get(table)
    if not masked:
        return "to_jsonb(r)"
    cols = ",".join(repr(column) for column in masked)
    return f"checklist.epic_reference_masked(to_jsonb(r),ARRAY[{cols}])"


def mask_epic_row(table, raw):
    masked = EPIC_TRIGGER_MASKED.get(table, ())
    return {name: (None if name in masked else value)
            for name, value in raw.items() if not name.startswith("_")}


def source_status(family, line):
    """The source's Epic proof status of a record line, as the importer records it (CL-706)."""
    status = line["source_epic_payload"]
    return "valid" if family in STORAGE_JOB_FAMILIES and status == "payload_too_large" else status


def token_digest(tokens):
    return sha(",".join(token.encode("utf-8").hex() for token in tokens).encode("ascii"))


def summarize(groups):
    digest = hashlib.sha256()
    count = 0
    for kind, ident, project, size, proof in groups:
        count += size
        digest.update(canonical([(kind, ident, project), size, proof]) + b"\n")
    return count, digest.hexdigest()


def read_reference_proof(target):
    return summarize(target.rows(REFERENCE_PROOFS))


def read_compact_reference_proof(target):
    return summarize(target.rows(COMPACT_REFERENCE_PROOFS))


def verify_compact_layout(target, proof):
    """The dual-written compact layout holds exactly the verified Epic reference sets."""
    require(exact(read_compact_reference_proof(target), proof), "destination compact Epic reference layout differs")
    return proof


class EpicReferences:
    def __init__(self, db):
        self.db = db
        db.execute("""CREATE TABLE epic_reference_sets
                    (source BLOB PRIMARY KEY, targets BLOB NOT NULL) WITHOUT ROWID""")

    def add(self, source, targets):
        if not targets:
            return
        key = canonical(source)
        cached = self.db.execute("SELECT targets FROM epic_reference_sets WHERE source=?", (key,)).fetchone()
        combined = set(decode(zlib.decompress(cached[0]))) | targets if cached else targets
        compressed = zlib.compress(canonical(sorted(combined)), level=1)
        self.db.execute("INSERT OR REPLACE INTO epic_reference_sets VALUES (?,?)", (key, compressed))

    def verified_groups(self, rows):
        for kind, ident, project, size, observed in rows:
            source = (kind, ident, project)
            group = self.db.execute("DELETE FROM epic_reference_sets WHERE source=? RETURNING targets",
                                    (canonical(source),)).fetchone()
            require(group is not None, "unexpected or duplicate destination Epic reference source")
            tokens = decode(zlib.decompress(group[0]))
            require(exact((size, observed), (len(tokens), token_digest(tokens))),
                    "destination Epic reference set differs")
            yield kind, ident, project, size, observed
        remain = self.db.execute("SELECT 1 FROM epic_reference_sets LIMIT 1").fetchone()
        require(remain is None, "destination is missing an Epic reference source")

    def verify(self, target):
        return summarize(self.verified_groups(target.rows(REFERENCE_PROOFS)))
