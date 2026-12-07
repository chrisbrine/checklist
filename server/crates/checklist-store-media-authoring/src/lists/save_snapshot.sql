INSERT INTO checklist.query_snapshots(id,scope_sha256,query_sha256,expires_at,payload_id)
VALUES($1,$2,$3,statement_timestamp()+make_interval(secs=>$4),$5)
