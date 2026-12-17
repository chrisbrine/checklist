SELECT count(*), coalesce(sum(size), 0)::bigint,
       coalesce(bool_or(bucket <> $1 OR provider_version IS NOT NULL OR
        (state = 'trashed' AND (trash_key IS NULL OR trash_provider_version IS NOT NULL))), false)
FROM (SELECT bucket, size, state, provider_version, trash_key, trash_provider_version
      FROM checklist.objects
      WHERE bucket_role = 'managed' AND state IN ('available', 'trashed')
      LIMIT $2) candidate
