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
