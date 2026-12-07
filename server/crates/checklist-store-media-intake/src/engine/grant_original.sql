WITH times AS (SELECT clock_timestamp() AS now), reader AS (
   INSERT INTO checklist.storage_holds
       (id,project_id,object_id,revision,owner_reference_id,kind,state,expires_at,details)
   SELECT $1,$2,$3,1,$4,'reader','active',now+make_interval(secs=>$5+901),$6 FROM times
   RETURNING expires_at
), grant_row AS (
   INSERT INTO checklist.transfer_grants
       (id,object_id,method,source_scope,generation,locator,expected_bytes,hold_id,
        created_at,expires_at,issuer_id,issuer_generation)
   SELECT $7,$3,'GET',$8,$9,$10,$11,$1,now,
       now+make_interval(secs=>$5),$12,$13 FROM times CROSS JOIN reader
   RETURNING expires_at
)
SELECT expires_at FROM grant_row
