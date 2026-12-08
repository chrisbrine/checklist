"""Many managed attachments, so object copies span two batches and run in parallel."""

import hashlib
from pathlib import Path

SMALL = 520
MULTIPART = 3
LIMITS = Path(__file__).parents[3] / "checklist-move-json/src/limits.txt"
# The importer's multipart part size, so the last objects need more than one part.
PART_BYTES = next(int(line.split()[1]) for line in LIMITS.read_text().splitlines()
                  if line.startswith("multipart_part_bytes "))


def add_many_objects(bundle, files, specified, record, ticket, project):
    inventory = []
    for index in range(SMALL + MULTIPART):
        body = f"many-objects fixture bytes {index}\n".encode()
        if index >= SMALL:
            body *= PART_BYTES // len(body) + 2
        sha = hashlib.sha256(body).hexdigest()
        path = f"managed/{sha}"
        (bundle / path).write_bytes(body)
        files.append(dict(path=path, bytes=str(len(body)), sha256=sha, record_count=0))
        ident = f"many-attachment-{index:04d}"
        specified["attachment"].append(record(ident, task_id=ticket, name=f"many-{index}.txt", mode="managed",
                                              availability="available", size=len(body), sha256=sha))
        inventory.append(dict(state="captured", source_locator=f"objects/many-{index}.txt", executable=False,
                              kind="file", bytes=str(len(body)), sha256=sha, locator=path,
                              source=dict(family="attachment", source_ref=ident, representation="original",
                                          project_id=project, ticket_id=ticket)))
    return inventory
