WITH seen AS (
   INSERT INTO pg_temp.move_receipt_names (id,name) VALUES ($1,$2)
   ON CONFLICT (id) DO UPDATE SET name=excluded.name
   WHERE move_receipt_names.name=excluded.name RETURNING id
), reserved AS (
   INSERT INTO checklist.legacy_command_ids SELECT id FROM seen ON CONFLICT DO NOTHING
) SELECT EXISTS (SELECT FROM seen)
