INSERT INTO checklist.uploads
    (id,object_id,principal,grant_generation,staging_key,expires_at,state,revision,
     issuer_id,issuer_generation,authority_epoch,incarnation,capability,previous_object_id,ticket_revision)
VALUES ($1,$2,$3,$4,$5,clock_timestamp()+interval '24 hours','reserved',1,$6,$7,$8,$9,$10,$11,$12)
RETURNING expires_at
