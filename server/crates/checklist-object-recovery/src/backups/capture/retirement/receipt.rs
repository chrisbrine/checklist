use super::{Error, FileProof, Locator, ManifestLocator, Res, RetirementRun};
use sqlx::PgConnection;
use std::fmt::Write as _;

pub(super) async fn fetch_dispatch(
    tx: &mut PgConnection,
    run: &RetirementRun<'_>,
    start: i64,
) -> Res<Option<String>> {
    sqlx::query_scalar(
        "SELECT r.details->>'dispatch' FROM checklist.internal_receipts r
         JOIN checklist.backup_generations g ON g.id=r.subject_id
         WHERE r.id=$1 AND (r.details->>'next')::bigint=$2 AND g.state='retiring' AND g.retirement=$3
           AND NOT g.pinned AND g.upgrade_protection IS NULL
           AND NOT EXISTS(SELECT FROM checklist.backup_object_pins p WHERE p.backup_id=g.id AND p.released_at IS NULL)
           AND NOT EXISTS(SELECT FROM checklist.storage_holds h WHERE h.owner_reference_id=g.id
                                                     AND h.kind='restore_backup' AND h.state='active')
         FOR UPDATE OF g,r",
    ).bind(&run.receipt).bind(start).bind(run.intent).fetch_optional(tx).await?.ok_or(Error::Unproved)
}
pub(super) fn dispatch_token(start: i64, locators: &[Locator]) -> String {
    if locators.len() == 1 {
        return locators[0].key().to_owned();
    }
    let mut h = ring::digest::Context::new(&ring::digest::SHA256);
    locators.iter().for_each(|l| {
        h.update(l.key().as_bytes());
        h.update(b"\n");
    });
    let init = format!("batch:{start}:{}:", locators.len());
    h.finish().as_ref().iter().fold(init, |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}
pub(super) async fn start_retirement(
    db: &mut PgConnection,
    run: &RetirementRun<'_>,
    row: &ManifestLocator,
    proof: FileProof,
) -> Res<(bool, i64, Option<i64>)> {
    let gen_id = run.generation.to_string();
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
         SELECT $1,'backup_trash',1,g.id,'pending',clock_timestamp(),jsonb_build_object('next',0)
         FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object
         WHERE g.id=$2 AND g.state='retiring' AND g.retirement=$3 AND (m.id,m.revision)=($4,$5)
           AND m.object_key=$6 AND m.bucket=$7 AND m.sha256=$8 AND m.size=$9
         ON CONFLICT(id) DO NOTHING",
    ).bind(&run.receipt).bind(&gen_id).bind(run.intent).bind(row.object_id)
        .bind(row.object_revision).bind(&row.key).bind(&row.bucket).bind(proof.sha256.as_slice()).bind(row.size)
        .execute(&mut *db).await?;
    sqlx::query_as(
        "SELECT r.state='complete',(r.details->>'next')::bigint,
                CASE WHEN g.storage_format='incremental_v2'
                     THEN (r.details->>'object_count')::bigint
                     ELSE COALESCE((r.details->>'object_count')::bigint,g.object_count) END
         FROM checklist.internal_receipts r
         JOIN checklist.backup_generations g ON g.id=r.subject_id AND g.state='retiring' AND g.retirement=$3
         WHERE r.id=$1 AND r.subject_id=$2 AND r.family='backup_trash'",
    ).bind(&run.receipt).bind(&gen_id).bind(run.intent).fetch_optional(&mut *db).await?.ok_or(Error::Changed)
}
