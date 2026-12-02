-- SchemaMigrations.currentSQL and deliveryLookupIndexSQL (schema 6).
CREATE TABLE metadata(key TEXT COLLATE checklist_storage_v2 PRIMARY KEY, value TEXT COLLATE checklist_storage_v2 NOT NULL);
CREATE TABLE records(id TEXT COLLATE checklist_storage_v2 PRIMARY KEY, project_id TEXT COLLATE checklist_storage_v2, type TEXT COLLATE checklist_storage_v2 NOT NULL, revision INTEGER NOT NULL, data TEXT COLLATE checklist_storage_v2 NOT NULL);
CREATE INDEX records_scope ON records(project_id,type);
CREATE TABLE commands(principal TEXT COLLATE checklist_storage_v2 NOT NULL, command_id TEXT COLLATE checklist_storage_v2 NOT NULL, digest TEXT COLLATE checklist_storage_v2 NOT NULL, result TEXT COLLATE checklist_storage_v2 NOT NULL, PRIMARY KEY(principal,command_id));
CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT COLLATE checklist_storage_v2 NOT NULL UNIQUE, project_id TEXT COLLATE checklist_storage_v2, entity_id TEXT COLLATE checklist_storage_v2, actor TEXT COLLATE checklist_storage_v2 NOT NULL, kind TEXT COLLATE checklist_storage_v2 NOT NULL, occurred_at TEXT COLLATE checklist_storage_v2 NOT NULL, data TEXT COLLATE checklist_storage_v2 NOT NULL);
CREATE INDEX events_scope ON events(project_id,entity_id,seq);
CREATE TABLE cursors(token TEXT COLLATE checklist_storage_v2 PRIMARY KEY, principal TEXT COLLATE checklist_storage_v2 NOT NULL, scope TEXT COLLATE checklist_storage_v2 NOT NULL, sequence INTEGER NOT NULL, incarnation TEXT COLLATE checklist_storage_v2 NOT NULL, created_at REAL NOT NULL);
CREATE INDEX records_delivery_message ON records(project_id,json_extract(data,'$.message_id') COLLATE BINARY) WHERE type='delivery' AND json_extract(data,'$.message_id') IS NOT NULL;
CREATE INDEX records_delivery_recipient_generation ON records(project_id,json_extract(data,'$.recipient_session_id') COLLATE BINARY,json_extract(data,'$.recipient_authorization_generation') COLLATE BINARY) WHERE type='delivery' AND json_extract(data,'$.recipient_authorization_generation') IS NOT NULL;
PRAGMA user_version=6;
