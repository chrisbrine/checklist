use super::{Error, primary};
use crate::versions::{Authority, Issuer, hash_bytes};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::TryStreamExt;
use ring::{
    aead, digest,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

const DEFAULT_LIMIT: i32 = 50;
const MAX_LIMIT: i32 = 200;
const MAX_PAGE_BYTES: usize = 256 * 1024;
const PURPOSE: &[u8] = b"checklist.clear_schedule.v1";

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub ticket_id: Option<String>,
    pub kind: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub due_before: Option<OffsetDateTime>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    pub schedule_id: Uuid,
    pub digest: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Summary {
    pub id: Uuid,
    pub project_id: String,
    pub item_count: i32,
    pub logical_bytes: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    pub digest: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ScheduledObject {
    pub id: Uuid,
    pub object_version: i64,
    pub object_revision: i64,
    pub policy_revision: i64,
    pub settings_revision: i64,
    pub ticket_revision: i64,
    pub size: i64,
    pub sha256: String,
    #[serde(with = "time::serde::rfc3339")]
    pub due_at: OffsetDateTime,
    pub project_id: String,
    pub ticket_id: String,
    pub kind: String,
    pub display_name: String,
    pub state: String,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Page {
    #[serde(flatten)]
    pub summary: Summary,
    pub items: Vec<ScheduledObject>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    id: Uuid,
    ordinal: i32,
    scope: [u8; 32],
}

pub struct ClearSchedules {
    primary: PgPool,
    incarnation: Uuid,
    key: aead::LessSafeKey,
}

impl ClearSchedules {
    pub fn new(primary: PgPool, incarnation: Uuid, key: &[u8; 32]) -> Self {
        Self {
            primary,
            incarnation,
            key: aead::LessSafeKey::new(
                aead::UnboundKey::new(&aead::AES_256_GCM, key).expect("32-byte key"),
            ),
        }
    }

    pub async fn create(
        &self,
        issuer: &Issuer<'_>,
        project: &str,
        filter: &Filter,
        limit: Option<i32>,
    ) -> Result<Page, Error> {
        let limit = page_limit(limit)?;
        let mut tx = self.primary.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let scope = owner_scope(&mut tx, issuer, project).await?;
        let summary = freeze(&mut tx, project, &scope, filter).await?;
        let page = self.read_rows(&mut tx, summary, 0, limit, scope).await?;
        tx.commit().await?;
        Ok(page)
    }

    pub async fn page(
        &self,
        issuer: &Issuer<'_>,
        project: &str,
        cursor: &str,
        limit: Option<i32>,
    ) -> Result<Page, Error> {
        let limit = page_limit(limit)?;
        let parsed = self.open(cursor)?;
        let mut tx = self.primary.begin().await?;
        primary(&mut tx, self.incarnation)
            .await
            .map_err(|_| Error::CursorReset)?;
        let scope = owner_scope(&mut tx, issuer, project)
            .await
            .map_err(|err| match err {
                Error::Forbidden => Error::CursorReset,
                other => other,
            })?;
        if scope != parsed.scope {
            return Err(Error::CursorReset);
        }
        let summary = sqlx::query_as::<_, Summary>(
            "SELECT id,project_id::text,item_count,logical_bytes::bigint,expires_at,
                    encode(manifest_digest,'hex') AS digest
             FROM checklist.clear_schedules WHERE id=$1 AND project_id=$2 AND scope_digest=$3
               AND expires_at>statement_timestamp() AND manifest_digest IS NOT NULL FOR SHARE",
        )
        .bind(parsed.id)
        .bind(project)
        .bind(scope.as_slice())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::CursorReset)?;
        let page = self
            .read_rows(&mut tx, summary, parsed.ordinal, limit, scope)
            .await?;
        tx.commit().await?;
        Ok(page)
    }

    async fn read_rows(
        &self,
        db: &mut PgConnection,
        summary: Summary,
        ordinal: i32,
        limit: i32,
        scope: [u8; 32],
    ) -> Result<Page, Error> {
        // Reserve the envelope with the longest possible cursor for this page.
        // "false" also covers the one-byte-shorter "true".
        let id = summary.id;
        let mut page = Page {
            summary,
            items: Vec::new(),
            has_more: false,
            next_cursor: Some(self.seal(&Cursor {
                id,
                ordinal: ordinal + limit,
                scope,
            })?),
        };
        let mut bytes = serde_json::to_vec(&page)
            .map_err(|_| Error::Unproved)?
            .len();
        let mut rows = sqlx::query_scalar::<_, Json<ScheduledObject>>(
            "SELECT value FROM checklist.clear_schedules s
             CROSS JOIN LATERAL jsonb_path_query(s.manifest,
                '$[$first to $last]',jsonb_build_object('first',$2::integer,'last',$3::integer))
                  WITH ORDINALITY AS item(value,position)
             WHERE s.id=$1 ORDER BY item.position",
        )
        .bind(page.summary.id)
        .bind(ordinal)
        .bind(ordinal + limit - 1)
        .fetch(db);
        while let Some(Json(item)) = rows.try_next().await? {
            let item_bytes = serde_json::to_vec(&item)
                .map_err(|_| Error::Unproved)?
                .len();
            let with_item = bytes + item_bytes + usize::from(!page.items.is_empty());
            if with_item > MAX_PAGE_BYTES {
                if page.items.is_empty() {
                    return Err(Error::Unproved);
                }
                break;
            }
            bytes = with_item;
            page.items.push(item);
        }
        let end = ordinal + page.items.len() as i32;
        page.has_more = end < page.summary.item_count;
        page.next_cursor = page
            .has_more
            .then(|| {
                self.seal(&Cursor {
                    id: page.summary.id,
                    ordinal: end,
                    scope,
                })
            })
            .transpose()?;
        Ok(page)
    }

    fn seal(&self, cursor: &Cursor) -> Result<String, Error> {
        let mut nonce = [0; aead::NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| Error::Unproved)?;
        let mut bytes = serde_json::to_vec(cursor).map_err(|_| Error::Unproved)?;
        self.key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(PURPOSE),
                &mut bytes,
            )
            .map_err(|_| Error::Unproved)?;
        Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &bytes].concat()))
    }

    fn open(&self, cursor: &str) -> Result<Cursor, Error> {
        if cursor.len() > 512 {
            return Err(Error::CursorReset);
        }
        let mut raw = URL_SAFE_NO_PAD
            .decode(cursor)
            .map_err(|_| Error::CursorReset)?;
        let (nonce, body) = raw
            .split_at_mut_checked(aead::NONCE_LEN)
            .ok_or(Error::CursorReset)?;
        let nonce =
            aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::CursorReset)?;
        let bytes = self
            .key
            .open_in_place(nonce, aead::Aad::from(PURPOSE), body)
            .map_err(|_| Error::CursorReset)?;
        serde_json::from_slice(bytes).map_err(|_| Error::CursorReset)
    }
}

/// Runs in the actual owner-signed commit transaction. The scope is rebuilt
/// from its verified device and current grant, never from a presented cursor.
pub async fn apply(
    db: &mut PgConnection,
    issuer: &Issuer<'_>,
    project: &str,
    request: &Apply,
    job: Uuid,
) -> Result<(), Error> {
    let scope = owner_scope(db, issuer, project).await?;
    let digest = hash_bytes(&request.digest).map_err(|_| Error::Changed)?;
    pin(
        db,
        project,
        request.schedule_id,
        &scope,
        &digest,
        job,
        Some(issuer.id),
    )
    .await
}

/// Automatic callers take a fresh bounded set and go through the same pin and
/// per-item checks. Their service-only scope cannot author an owner apply.
pub async fn automatic(
    db: &mut PgConnection,
    project: &str,
    filter: &Filter,
    job: Uuid,
) -> Result<Summary, Error> {
    let scope = fingerprint(&("automatic", project))?;
    let summary = freeze(db, project, &scope, filter).await?;
    let digest = hash_bytes(&summary.digest).map_err(|_| Error::Unproved)?;
    pin(db, project, summary.id, &scope, &digest, job, None).await?;
    Ok(summary)
}

/// The caller holds a verified-primary write and enqueues the frozen job in
/// the same transaction. A keyset advances even when the candidate changes.
pub async fn automatic_candidate(
    db: &mut PgConnection,
    after: Option<(&str, &str)>,
) -> Result<Option<(String, String, OffsetDateTime)>, Error> {
    super::lock(db).await?;
    let (project, ticket) = after.unzip();
    Ok(sqlx::query_as(
        "SELECT t.project_id::text,t.id::text,statement_timestamp()
         FROM checklist.tickets t JOIN checklist.statuses s
           ON (s.project_id,s.id)=(t.project_id,t.status_id)
         JOIN checklist.projects p ON p.id=t.project_id AND NOT p.archived
         WHERE ($1::text IS NULL OR (t.project_id,t.id)>($1,$2)) AND t.closed_at IS NOT NULL
           AND (t.purged OR s.category IN ('done','completed','canceled','cancelled'))
           AND EXISTS(SELECT FROM checklist.objects o WHERE (o.project_id,o.ticket_id)=(t.project_id,t.id)
                AND o.bucket_role='managed' AND o.state='available' AND o.retain_until<=statement_timestamp()
                AND checklist.clear_object_reason(o,statement_timestamp()) IS NULL)
           AND NOT EXISTS(SELECT FROM checklist.storage_jobs j WHERE j.project_id=t.project_id
                AND j.state IN ('queued','running') AND (j.task_id=t.id
                  OR (j.kind='object_clear_schedule' AND j.details->>'automatic_ticket_id'=t.id)))
         ORDER BY t.project_id,t.id LIMIT 1",
    ).bind(project).bind(ticket).fetch_optional(db).await?)
}

async fn freeze(
    db: &mut PgConnection,
    project: &str,
    scope: &[u8; 32],
    filter: &Filter,
) -> Result<Summary, Error> {
    let shape = fingerprint(filter)?;
    sqlx::query_as(include_str!("schedule.sql"))
        .bind(Uuid::new_v4())
        .bind(project)
        .bind(scope.as_slice())
        .bind(&filter.ticket_id)
        .bind(&filter.kind)
        .bind(filter.due_before)
        .bind(shape.as_slice())
        .fetch_optional(db)
        .await?
        .ok_or(Error::ScheduleLimit)
}

async fn pin(
    db: &mut PgConnection,
    project: &str,
    schedule: Uuid,
    scope: &[u8; 32],
    digest: &[u8; 32],
    job: Uuid,
    owner_device_id: Option<&str>,
) -> Result<(), Error> {
    let count: i32 = sqlx::query_scalar(
        "SELECT item_count FROM checklist.clear_schedules
         WHERE id=$1 AND project_id=$2 AND scope_digest=$3 AND manifest_digest=$4
           AND applied_job_id IS NULL AND expires_at>clock_timestamp() FOR UPDATE",
    )
    .bind(schedule)
    .bind(project)
    .bind(scope.as_slice())
    .bind(digest.as_slice())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Changed)?;
    sqlx::query(
        "INSERT INTO checklist.storage_jobs
          (id,project_id,revision,kind,state,created_at,updated_at,item_count,processed_count,cleared_bytes,details)
         SELECT $1,$2,1,'object_clear_schedule','queued',clock_timestamp(),clock_timestamp(),$3,0,0,
                jsonb_build_object('incarnation',incarnation,'schedule_id',$4::uuid,
                                   'owner_device_id',$5::text)
         FROM checklist.installation WHERE singleton AND admission_mode='writable'",
    ).bind(job.to_string()).bind(project).bind(i64::from(count)).bind(schedule).bind(owner_device_id)
        .execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.clear_schedules SET applied_job_id=$2 WHERE id=$1")
        .bind(schedule)
        .bind(job.to_string())
        .execute(db)
        .await?;
    Ok(())
}

/// Retire expired review documents in bounded maintenance turns. Item
/// receipts stay in the storage job journal and keep their ordinal and size.
pub async fn retire_expired(db: &mut PgConnection) -> Result<u64, Error> {
    Ok(sqlx::query(
        "WITH due AS (SELECT s.id FROM checklist.clear_schedules s
             LEFT JOIN checklist.storage_jobs j ON j.id=s.applied_job_id
             WHERE s.expires_at<=clock_timestamp() AND (s.applied_job_id IS NULL OR j.state='complete')
             ORDER BY s.expires_at,s.id LIMIT 128 FOR UPDATE OF s SKIP LOCKED)
         DELETE FROM checklist.clear_schedules s USING due WHERE s.id=due.id",
    ).execute(db).await?.rows_affected())
}

pub(crate) fn page_limit(limit: Option<i32>) -> Result<i32, Error> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if (1..=MAX_LIMIT).contains(&limit) {
        Ok(limit)
    } else {
        Err(Error::Changed)
    }
}

async fn owner_scope(
    db: &mut PgConnection,
    issuer: &Issuer<'_>,
    project: &str,
) -> Result<[u8; 32], Error> {
    if !issuer.owner {
        return Err(Error::Forbidden);
    }
    let Authority {
        principal,
        issuer_generation,
        grant_generation,
        epoch,
        incarnation,
    } = issuer.lock(db, project).await.map_err(|err| match err {
        crate::versions::Error::Store(error) => Error::Database(error),
        _ => Error::Forbidden,
    })?;
    fingerprint(&(
        issuer.id,
        principal,
        issuer_generation,
        grant_generation,
        epoch,
        incarnation,
        project,
    ))
}

/// Reuse the reviewed digest, which already binds the device and both grant
/// generations. Take the identity locks before the retention and job locks.
pub(crate) async fn worker_authorized(
    db: &mut PgConnection,
    worker_job: Uuid,
    incarnation: Uuid,
) -> Result<bool, Error> {
    let (project, owner, scope): (String, Option<String>, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT j.project_id::text,j.details->>'owner_device_id',s.scope_digest::bytea
         FROM checklist.worker_jobs w JOIN checklist.storage_jobs j ON j.id=w.target_id
         LEFT JOIN checklist.clear_schedules s ON s.applied_job_id=j.id AND s.project_id=j.project_id
           AND j.details->>'schedule_id'=s.id::text
         WHERE w.id=$1 AND w.kind='object_clear_schedule' AND j.kind=w.kind
           AND j.details->>'incarnation'=$2",
    )
    .bind(worker_job)
    .bind(incarnation.to_string())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Forbidden)?;
    let Some(scope) = scope else { return Ok(false) };
    let current = if let Some(owner) = owner.as_deref() {
        let issuer = Issuer {
            id: owner,
            owner: true,
            capability: "owner",
            write: true,
        };
        match owner_scope(db, &issuer, &project).await {
            Ok(current) => current,
            Err(Error::Forbidden) => return Ok(false),
            Err(error) => return Err(error),
        }
    } else {
        fingerprint(&("automatic", &project))?
    };
    Ok(current.as_slice() == scope)
}

pub(crate) fn fingerprint(value: &impl Serialize) -> Result<[u8; 32], Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Unproved)?;
    Ok(digest::digest(&digest::SHA256, &bytes)
        .as_ref()
        .try_into()
        .expect("SHA-256"))
}

pub(crate) async fn next(
    db: &mut PgConnection,
    job: &str,
) -> Result<Option<(i64, Json<ScheduledObject>)>, Error> {
    Ok(sqlx::query_as(
        "SELECT j.processed_count, s.manifest->j.processed_count::integer
         FROM checklist.clear_schedules s JOIN checklist.storage_jobs j ON j.id=s.applied_job_id
         WHERE j.id=$1 AND j.processed_count < j.item_count
         FOR UPDATE OF j",
    )
    .bind(job)
    .fetch_optional(db)
    .await?)
}

pub(crate) async fn record(
    db: &mut PgConnection,
    job: &str,
    ordinal: i64,
    item: &ScheduledObject,
    state: &str,
    reason: Option<&str>,
) -> Result<(), Error> {
    let descriptor = serde_json::to_value(item).map_err(|_| Error::Unproved)?;
    sqlx::query(
        "INSERT INTO checklist.storage_job_items
         (job_id,section,ordinal,object_id,state,reason,size,descriptor)
         VALUES ($1,'clear_schedule',$2,$3,$4,$5,$6,$7)",
    )
    .bind(job)
    .bind(ordinal)
    .bind(item.id)
    .bind(state)
    .bind(reason)
    .bind(item.size)
    .bind(descriptor)
    .execute(&mut *db)
    .await?;
    let changed = sqlx::query(
        "UPDATE checklist.storage_jobs SET processed_count=processed_count+1,
         cleared_bytes=cleared_bytes+$3, revision=revision+1,updated_at=clock_timestamp(),
         state=CASE WHEN processed_count+1=item_count THEN 'complete' ELSE 'running' END,
         completed_at=CASE WHEN processed_count+1=item_count THEN clock_timestamp() END
         WHERE id=$1 AND processed_count=$2",
    )
    .bind(job)
    .bind(ordinal)
    .bind(if state == "removed" { item.size } else { 0 })
    .execute(db)
    .await?;
    if changed.rows_affected() == 1 {
        Ok(())
    } else {
        Err(Error::Changed)
    }
}

pub async fn result_page(
    db: &mut PgConnection,
    issuer: &Issuer<'_>,
    project: &str,
    job: Uuid,
    ordinal: i64,
    limit: Option<i32>,
) -> Result<Value, Error> {
    let limit = page_limit(limit)?;
    if !(0..=20_000).contains(&ordinal) {
        return Err(Error::Changed);
    }
    owner_scope(db, issuer, project).await?;
    sqlx::query_scalar(
        "SELECT jsonb_build_object('job_id',j.id,'status',j.state,'item_count',j.item_count,
             'processed_count',j.processed_count,'removed_bytes',j.cleared_bytes,
             'items',coalesce(r.items,'[]'),'next_ordinal',r.next_ordinal)
         FROM checklist.storage_jobs j CROSS JOIN LATERAL (
            SELECT jsonb_agg(jsonb_build_object('ordinal',ordinal,'object_id',object_id,
                        'state',state,'reason',reason,'size',size) ORDER BY ordinal) AS items,
                   CASE WHEN max(ordinal)+1<j.processed_count THEN max(ordinal)+1 END AS next_ordinal
            FROM (SELECT * FROM checklist.storage_job_items WHERE job_id=j.id
                    AND section='clear_schedule' AND ordinal>=$3 ORDER BY ordinal LIMIT $4) page
         ) r WHERE j.id=$1 AND j.project_id=$2 AND j.kind='object_clear_schedule'",
    ).bind(job.to_string()).bind(project).bind(ordinal).bind(limit)
        .fetch_optional(db).await?.ok_or(Error::Missing)
}
