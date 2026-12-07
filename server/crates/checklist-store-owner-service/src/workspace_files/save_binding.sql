INSERT INTO checklist.owner_workspaces
    (project_id,revision,machine_id,machine_generation,machine_grant_generation,
     incarnation,authority_epoch,root_ref,root_fingerprint,label,owner_proof_id)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
ON CONFLICT (project_id) DO UPDATE SET
    revision=excluded.revision, machine_id=excluded.machine_id, machine_generation=excluded.machine_generation,
    machine_grant_generation=excluded.machine_grant_generation, incarnation=excluded.incarnation,
    authority_epoch=excluded.authority_epoch, root_ref=excluded.root_ref,
    root_fingerprint=excluded.root_fingerprint, label=excluded.label, owner_proof_id=excluded.owner_proof_id
