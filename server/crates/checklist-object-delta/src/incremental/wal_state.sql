SELECT (pg_control_system()).system_identifier::text AS system_identifier,
       (pg_control_checkpoint()).timeline_id::bigint AS timeline,
       i.event_head,
       i.authority_epoch::bigint AS authority_epoch,
       (SELECT encode(sha256(convert_to(coalesce(string_agg(
           version::text || ':' || encode(checksum, 'hex') || ':' || success::text || E'\n',
           '' ORDER BY version), ''), 'UTF8')), 'hex')
        FROM public._sqlx_migrations) AS ledger_sha256,
       has_function_privilege('pg_catalog.pg_create_restore_point(text)', 'EXECUTE') AS can_restore_point,
       has_function_privilege('pg_catalog.pg_switch_wal()', 'EXECUTE') AS can_switch_wal
FROM checklist.installation i
WHERE i.singleton
