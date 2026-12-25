use super::fixtures::PROJECT;
use checklist_domain::{identity::encode_secret, media_authoring::sha256};
use checklist_store_media_authoring::{self as media, Record, manifest::PAGE_MEMBERS};
use checklist_store_media_decisions::build_manifest;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub(super) const NOW: &str = "2026-12-25T10:00:00.000000Z";
pub(super) const BUCKET: &str = "fixture-managed";
pub(super) const CONTENT: &[u8] = b"\0\0\0\x18ftypisomMEDIA-REVIEW-FIXTURE-0123456789";

pub(super) fn rec(family: &'static str, id: &str, mut body: Value) -> Record {
    rec_in(PROJECT, family, id, {
        body["id"] = json!(id);
        body
    })
}

pub(super) fn rec_in(project: &str, family: &'static str, id: &str, mut body: Value) -> Record {
    body["id"] = json!(id);
    body["project_id"] = json!(project);
    if body.get("revision").is_none() {
        body["revision"] = json!(1);
    }
    if body.get("origin").is_none() {
        body["origin"] = json!("human_ui");
    }
    if body.get("author_session_id").is_none() {
        body["author_session_id"] = json!("human");
    }
    if body.get("created_at").is_none() {
        body["created_at"] = json!(NOW);
    }
    Record { family, body }
}

pub(super) async fn insert(db: &mut PgConnection, row: &Record) {
    media::insert_record(db, row, None).await.unwrap();
}

pub(super) fn default_schema(type_id: &str) -> Value {
    json!({
        "schema_version": 1,
        "id": type_id,
        "name": "Review Type",
        "layout": {
            "kind": "image_compare",
            "loop": true,
            "review_in_draft": true,
            "frame_rate": 24.0,
            "primary_slot_id": "take",
            "reference_slot_ids": ["ref"]
        },
        "slots": [
            {"id": "take", "label": "Take", "kind": "image", "required": true},
            {"id": "ref", "label": "Reference", "kind": "image", "required": false},
            {"id": "notes", "label": "Script", "kind": "text", "required": false}
        ],
        "fields": [
            {"id": "character", "label": "Character", "kind": "choice", "choices": ["Fox", "Bear", "Owl"]},
            {"id": "direction", "label": "Direction", "kind": "short_text"},
            {"id": "a,b", "label": "Comma Field", "kind": "short_text"}
        ]
    })
}

pub(super) async fn seed_type_and_def(
    db: &mut PgConnection,
    project: &str,
    type_id: &str,
    def_id: &str,
    title: &str,
    schema: Value,
) -> (Record, Record) {
    let typ = rec_in(
        project,
        media::TYPE,
        type_id,
        json!({
            "title": title,
            "state": "adopted",
            "enabled": true,
            "adopted_revision_id": def_id,
            "host_path": "/private/host/should/never/leak",
            "secret_token": "top-secret-type"
        }),
    );
    let def = rec_in(
        project,
        media::DEFINITION,
        def_id,
        json!({
            "type_id": type_id,
            "rubric": "Check silhouette and motion.",
            "schema": schema,
            "transfer_handle": "private-handle"
        }),
    );
    insert(db, &typ).await;
    insert(db, &def).await;
    (typ, def)
}

pub(super) async fn seed_object(
    db: &mut PgConnection,
    project: &str,
    target_id: &str,
    name: &str,
    version: i64,
) -> Uuid {
    let id = Uuid::new_v4();
    let key = format!("projects/{project}/shared/media/{id}/v{version}/{name}");
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,project_id,kind,revision,object_version,bucket,object_key,
          display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'media',1,$3,$4,$5,$6,$7,sha256($8),'available',now(),now())",
    )
    .bind(id)
    .bind(project)
    .bind(version)
    .bind(BUCKET)
    .bind(key)
    .bind(name)
    .bind(CONTENT.len() as i64)
    .bind(CONTENT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,active)
         VALUES ($1,'media_item_target',$2,'original',$3,true)",
    )
    .bind(id)
    .bind(target_id)
    .bind(project)
    .execute(&mut *db)
    .await
    .unwrap();
    id
}

pub(super) async fn seed_objects_batch(
    db: &mut PgConnection,
    project: &str,
    target_id: &str,
    names: &[String],
    version: i64,
) -> Vec<Uuid> {
    let ids: Vec<Uuid> = (0..names.len()).map(|_| Uuid::new_v4()).collect();
    let keys: Vec<String> = ids
        .iter()
        .zip(names)
        .map(|(id, n)| format!("projects/{project}/shared/media/{id}/v{version}/{n}"))
        .collect();
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,project_id,kind,revision,object_version,bucket,object_key,
          display_name,size,sha256,state,created_at,updated_at)
         SELECT id, id, $1, 'media', 1, $2, $3, key, name, $4, sha256($5), 'available', now(), now()
         FROM unnest($6::uuid[], $7::text[], $8::text[]) AS t(id, key, name)",
    )
    .bind(project)
    .bind(version)
    .bind(BUCKET)
    .bind(CONTENT.len() as i64)
    .bind(CONTENT)
    .bind(&ids)
    .bind(&keys)
    .bind(names)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,active)
         SELECT id, 'media_item_target', $1, 'original', $2, true
         FROM unnest($3::uuid[]) AS t(id)",
    )
    .bind(target_id)
    .bind(project)
    .bind(&ids)
    .execute(&mut *db)
    .await
    .unwrap();
    ids
}

pub(super) fn b64_url(bytes: &[u8]) -> String {
    encode_secret(bytes)
}

pub(super) fn basis_pair(seed: &str) -> (String, String) {
    let raw = seed.as_bytes();
    let mut std = encode_secret(raw).replace('-', "+").replace('_', "/");
    while !std.len().is_multiple_of(4) {
        std.push('=');
    }
    (sha256(raw), std)
}

pub(super) async fn seed_inline_manifest(
    db: &mut PgConnection,
    round: &Record,
    def: &Record,
    ctx: &Record,
    manifest_id: &str,
    pairs: &[(&Record, &Record)],
) -> Record {
    let body = build_manifest(round, def, ctx, pairs).unwrap();
    let manifest = rec_in(round.project(), media::MANIFEST, manifest_id, body);
    insert(db, &manifest).await;
    manifest
}

pub(super) async fn seed_paged_manifest(
    db: &mut PgConnection,
    round: &Record,
    def: &Record,
    ctx: &Record,
    manifest_id: &str,
    pairs: &[(&Record, &Record)],
) -> Record {
    let mut full = build_manifest(round, def, ctx, pairs).unwrap();
    let items = full["items"].as_array().cloned().unwrap_or_default();
    let total = items.len();
    let page_count = total.div_ceil(PAGE_MEMBERS);
    full.as_object_mut().unwrap().remove("items");
    full["item_count"] = json!(total);
    full["page_count"] = json!(page_count);
    let manifest = rec_in(round.project(), media::MANIFEST, manifest_id, full);
    insert(db, &manifest).await;
    let mut ids = Vec::with_capacity(page_count);
    let mut details = Vec::with_capacity(page_count);
    for (ord, chunk) in items.chunks(PAGE_MEMBERS).enumerate() {
        ids.push(format!("{manifest_id}-p{ord}"));
        details.push(json!({
            "round_id": round.id(),
            "manifest_id": manifest_id,
            "ordinal": ord,
            "items": chunk,
            "created_at": NOW
        }));
    }
    sqlx::query(
        "INSERT INTO checklist.media_records
         (project_id,id,revision,family,round_id,origin,authored_at,details)
         SELECT $1, id, 1, $2, $3, 'human_ui', $4::text::timestamptz, body
         FROM unnest($5::text[], $6::jsonb[]) AS t(id, body)",
    )
    .bind(round.project())
    .bind(media::manifest::PAGE_FAMILY)
    .bind(round.id())
    .bind(NOW)
    .bind(&ids)
    .bind(&details)
    .execute(&mut *db)
    .await
    .unwrap();
    manifest
}

pub(super) async fn ensure_ticket_scaffolding(pool: &PgPool, project: &str) {
    sqlx::query(
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
         VALUES ($1,'st-ready',1,'Ready','queued',1) ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics (project_id,id,key,revision,name)
         VALUES ($1,'ep-media','MD-E1',1,'Media Epic') ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn insert_ticket(pool: &PgPool, project: &str, id: &str, key: &str, title: &str) {
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES ($1,$2,$3,1,'ep-media','st-ready',$4,'ready')
         ON CONFLICT (project_id,id) DO NOTHING",
    )
    .bind(project)
    .bind(id)
    .bind(key)
    .bind(title)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn set_ticket_trashed(pool: &PgPool, project: &str, id: &str, trashed: bool) {
    sqlx::query(
        "UPDATE checklist.tickets SET trashed=$3, revision=revision+1
         WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(id)
    .bind(trashed)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) fn candidate_record(
    project: &str,
    round_id: &str,
    item_id: &str,
    cand_id: &str,
    slots: Value,
) -> Record {
    rec_in(
        project,
        media::CANDIDATE,
        cand_id,
        json!({
            "round_id": round_id,
            "item_id": item_id,
            "source_name": format!("Source {cand_id}"),
            "slots": slots,
            "host_path": "/private/candidate/path"
        }),
    )
}

pub(super) fn slot_obj(slot_id: &str, oid: Uuid, version: i64) -> Value {
    json!({
        "slot_id": slot_id,
        "object_id": oid,
        "object_version": version,
        "size": CONTENT.len(),
        "sha256": sha256(CONTENT)
    })
}
