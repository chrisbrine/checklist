SELECT pg_get_userbyid(relowner)::text,current_setting('role')
FROM pg_class WHERE oid='checklist.events'::regclass
  AND pg_get_userbyid(relowner)<>current_user
