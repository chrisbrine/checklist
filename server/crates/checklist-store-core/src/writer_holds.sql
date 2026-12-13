SELECT jsonb_build_object(
    'started_at',to_char(a.xact_start AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
    'duration_ms',extract(epoch FROM (statement_timestamp() - a.xact_start))*1000,
    'resource','writer','work','postgres_write_transaction','active',true)
FROM pg_stat_activity a
WHERE a.datname=current_database() AND a.pid<>pg_backend_pid()
  AND a.xact_start<statement_timestamp()-interval '1 second'
  AND EXISTS (
    SELECT FROM pg_locks l
    LEFT JOIN pg_class c ON l.relation=c.oid
    LEFT JOIN pg_namespace n ON c.relnamespace=n.oid
    WHERE l.pid=a.pid AND l.database=a.datid AND l.granted
      AND ((l.locktype='relation' AND n.nspname='checklist'
            AND l.mode IN ('RowExclusiveLock','ShareRowExclusiveLock','ExclusiveLock','AccessExclusiveLock'))
        OR (l.locktype='advisory' AND l.mode='ExclusiveLock' AND l.objsubid=1
            AND (l.classid::bigint << 32 | l.objid::bigint)=$1)))
ORDER BY a.xact_start LIMIT 64
