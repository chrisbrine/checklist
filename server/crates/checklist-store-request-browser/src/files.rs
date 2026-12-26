use super::*;
use checklist_store_owner::retained_inspection::{
    manifest_candidates, previous_form, project_targets,
};

const TOTALS: &str = concat!(
    include_str!("candidates.sql"),
    "SELECT jsonb_build_object('submitted',count(*) FILTER(WHERE kind='submitted')::text,
      'earlier_request',count(*) FILTER(WHERE kind='earlier_request')::text,
      'earlier_review',count(*) FILTER(WHERE kind='earlier_review')::text) FROM records"
);
const CANDIDATES:&str=concat!(include_str!("candidates.sql"),
    ", page AS MATERIALIZED (SELECT * FROM records ORDER BY created_at DESC,id DESC,ordinal LIMIT $4 OFFSET $5)
    SELECT request.task_id::text,CASE WHEN kind='earlier_request' THEN
      CASE WHEN value->>'replaced_at' ~ '^[0-9]{1,11}$'
        THEN jsonb_set(value,'{replaced_at}',to_jsonb(to_timestamp((value->>'replaced_at')::bigint)))
        ELSE value END ELSE
      jsonb_build_object('evidence',jsonb_build_object('artifact_refs',jsonb_build_array(value)),
        'created_at',created_at,'inspection_snapshots',(SELECT jsonb_agg(snap)
         FROM jsonb_array_elements(CASE WHEN jsonb_typeof(snapshots)='array' THEN snapshots ELSE '[]' END) snap
         WHERE coalesce(snap->>'attachment_id',snap->>'artifact_id')=coalesce(value->>'attachment_id',value->>'artifact_id')
           AND snap->>'sha256' IS NOT DISTINCT FROM value->>'sha256')) END
    FROM page CROSS JOIN request ORDER BY created_at DESC,id DESC,ordinal");

fn display(v: &Value) -> Value {
    let number = |key: &str| v[key].as_i64().map(|n| n.to_string());
    let digest = v["sha256"].as_str().filter(|v| {
        v.len() == 64
            && v.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    });
    json!({"attachment_id":v.get("attachment_id").unwrap_or(&v["recorded_attachment_id"]),
        "task_id":v["task_id"],"name":v["name"],"version":number("object_version"),
        "sha256":digest,"size":number("size"),"media_type":v["media_type"],
        "kept":v["availability"]!="not_retained","form_revision":number("form_revision"),
        "recorded_at":v["recorded_at"].as_str()})
}

impl Request<'_> {
    pub(super) async fn file_summary(
        &self,
        db: &mut PgConnection,
        item: &mut Value,
    ) -> Result<(), Error> {
        let target: Option<Value> = sqlx::query_scalar(concat!(
            "WITH target AS (SELECT project_id,task_id,target_attachment_id,target_digest
             FROM checklist.human_requests WHERE project_id=$1 AND id=$2) ",
            include_str!("../../checklist-store-owner/src/attachment.sql")
        ))
        .bind(self.project)
        .bind(self.id)
        .fetch_optional(&mut *db)
        .await?;
        item["files"] = json!(target.iter().map(display).collect::<Vec<_>>());
        item["file_totals"] = sqlx::query_scalar(TOTALS)
            .bind(self.project)
            .bind(self.id)
            .bind("all")
            .fetch_one(db)
            .await?;
        Ok(())
    }

    pub(super) async fn files_page(
        &self,
        db: &mut PgConnection,
        kind: &str,
        offset: i64,
        limit: usize,
    ) -> Result<Section, Error> {
        if !self.files {
            return Err(Error::CapabilityForbidden);
        }
        let records: Vec<(String, Value)> = sqlx::query_as(CANDIDATES)
            .bind(self.project)
            .bind(self.id)
            .bind(kind)
            .bind(limit as i64 + 1)
            .bind(offset)
            .fetch_all(&mut *db)
            .await?;
        let rows = match records.first() {
            Some((task, _)) => {
                project_targets(db, (self.project, task), candidates(&records, kind))
                    .await?
                    .iter()
                    .map(display)
                    .collect()
            }
            None => vec![],
        };
        Ok(Section {
            rows,
            meta: json!({"kind":kind}),
        })
    }
}

fn candidates(records: &[(String, Value)], kind: &str) -> Vec<Value> {
    records
        .iter()
        .filter_map(|(_, record)| match kind {
            "earlier_request" => previous_form(record),
            _ => manifest_candidates(record).pop(),
        })
        .collect()
}
