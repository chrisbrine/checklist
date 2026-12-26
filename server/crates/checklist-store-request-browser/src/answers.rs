use super::*;
use std::collections::{BTreeMap, BTreeSet};

const PROOFS:&str=concat!("WITH proof AS (",
    include_str!("../../checklist-store-owner/src/response_continuations.sql"),
    include_str!("../../checklist-store-core/src/response_proof.sql"),
    " AND m.task_id=(SELECT task_id FROM checklist.human_requests WHERE project_id=$1 AND id=$2)
        AND a.id=ANY($3::text[]) GROUP BY a.id HAVING count(*)=1) SELECT proof.id, d.place,d.name,d.state,d.total FROM proof LEFT JOIN LATERAL (
      SELECT place::text, CASE WHEN $4 THEN COALESCE(NULLIF(s.details->>'label',''),'Agent') END AS name,
        delivery.state, total::text
      FROM (SELECT row_number() OVER (ORDER BY id) AS place,recipient_session_id,state,count(*) OVER () AS total
        FROM checklist.deliveries WHERE project_id=$1 AND message_id=proof.message_id
        ORDER BY id LIMIT $5 OFFSET $6) delivery
      LEFT JOIN checklist.sessions s ON s.id=delivery.recipient_session_id
    ) d ON true ORDER BY proof.id,d.place::bigint");

type Names = BTreeMap<String, (Vec<Value>, String)>;
type Original = BTreeMap<String, (String, Value)>;

impl Request<'_> {
    async fn delivery(
        &self,
        db: &mut PgConnection,
        ids: &[&str],
        limit: i64,
        offset: i64,
    ) -> Result<Names, Error> {
        type Row = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as(PROOFS)
            .bind(self.project)
            .bind(self.id)
            .bind(ids)
            .bind(self.agents)
            .bind(limit)
            .bind(offset)
            .fetch_all(db)
            .await?;
        let mut names = Names::new();
        for (id, place, name, state, total) in rows {
            let entry = names
                .entry(id)
                .or_insert_with(|| (vec![], total.unwrap_or_else(|| "0".into())));
            let state = state
                .filter(|s| AnswerRecipient::known_state(s))
                .unwrap_or_else(|| "unknown".into());
            entry
                .0
                .extend(place.map(|place| json!(AnswerRecipient { place, name, state })));
        }
        Ok(names)
    }

    fn withheld(&self) -> Value {
        if self.agents {
            json!([])
        } else {
            json!(["recipients"])
        }
    }

    pub(super) async fn recipients(
        &self,
        db: &mut PgConnection,
        answer: &str,
        offset: i64,
        limit: usize,
    ) -> Result<Section, Error> {
        let mut names = self
            .delivery(db, &[answer], limit as i64 + 1, offset)
            .await?;
        let (rows, _) = names.remove(answer).ok_or(Error::NotFound)?;
        Ok(Section {
            rows,
            meta: json!({"request_id":self.id,"answer_id":answer,"withheld":self.withheld()}),
        })
    }

    async fn originals(
        &self,
        db: &mut PgConnection,
        revisions: &[&str],
    ) -> Result<Original, Error> {
        let rows:Vec<(String,Option<String>,Value)>=sqlx::query_as(
            "SELECT form_revision::text,NULL::text,form::jsonb FROM checklist.human_requests
             WHERE project_id=$1 AND id=$2 AND form_revision::text=ANY($3::text[])
             UNION ALL
             SELECT h->>'form_revision',h->>'form_identity',h
             FROM checklist.human_requests r CROSS JOIN LATERAL jsonb_array_elements(
                CASE WHEN jsonb_typeof(r.details->'form_history')='array' THEN r.details->'form_history' ELSE '[]' END) h
             WHERE r.project_id=$1 AND r.id=$2 AND h->>'form_revision'=ANY($3::text[])
               AND h->>'form_revision'<>r.form_revision::text AND h->>'form_identity' IS NOT NULL")
            .bind(self.project).bind(self.id).bind(revisions).fetch_all(db).await?;
        let mut out = Original::new();
        for (revision, digest, form) in rows {
            let identity = match digest {
                Some(d) => d,
                None => Digest::canonical(&form)?.to_string(),
            };
            let record = json!({"revision":revision,"fields":forms::fields(&form,true)});
            out.entry(revision)
                .and_modify(|v| v.0.clear())
                .or_insert((identity, record));
        }
        Ok(out)
    }

    pub(super) async fn history(
        &self,
        db: &mut PgConnection,
        offset: i64,
        limit: usize,
        detail: bool,
    ) -> Result<Section, Error> {
        let mut selected:Vec<(String,String,String,String,Value,i64)>=sqlx::query_as(
            "SELECT id::text,origin,form_revision::text,created_at::text,payload,count(*) OVER ()
             FROM checklist.request_responses WHERE project_id=$1 AND request_id=$2
                AND origin IN ('owner_verified','legacy_human') ORDER BY created_at DESC,id LIMIT $3 OFFSET $4")
            .bind(self.project).bind(self.id).bind(limit as i64+1).bind(offset).fetch_all(&mut *db).await?;
        let total = selected.first().map_or(0, |v| v.5);
        let more = selected.len() > limit;
        selected.truncate(limit);
        let raw: Vec<forms::Stored> = selected
            .into_iter()
            .map(|(i, o, r, c, p, _)| (i, o, r, c, p))
            .collect();
        let ids: Vec<_> = raw.iter().map(|r| r.0.as_str()).collect();
        let revisions: Vec<_> = raw.iter().map(|r| r.2.as_str()).collect();
        let originals = self.originals(db, &revisions).await?;
        let mut deliveries = self.delivery(db, &ids, 3, 0).await?;
        let identities: Vec<_> = raw.iter().map(|r| r.4["form_identity"].clone()).collect();
        let mut rows = forms::project(db, self.project, raw, true).await?;
        for row in &mut rows {
            let (list, n) = deliveries
                .remove(row["id"].as_str().ok_or(Error::Conflict)?)
                .unwrap_or_else(|| (vec![], "0".into()));
            row["recipients"] = json!(list);
            row["recipient_total"] = json!(n);
        }
        let mut page = bounded(rows, identities, originals, detail, more)?;
        if detail {
            page.meta["answer_total"] = json!(total.to_string())
        }
        page.meta["withheld"] = self.withheld();
        Ok(page)
    }
}

fn size(v: &Value) -> Result<usize, Error> {
    Ok(serde_json::to_vec(v).map_err(|_| Error::Conflict)?.len())
}

fn bounded(
    rows: Vec<Value>,
    identities: Vec<Value>,
    originals: Original,
    detail: bool,
    more: bool,
) -> Result<Section, Error> {
    let mut used = 32;
    let mut included = BTreeSet::new();
    let mut out = Vec::new();
    let mut forms = Vec::new();
    let budget = if detail { 1 << 20 } else { 2 << 20 };
    let mut next = more;
    for (mut row, identity) in rows.into_iter().zip(identities) {
        let rev = row["form_revision"]
            .as_str()
            .ok_or(Error::Conflict)?
            .to_owned();
        let original = originals
            .get(&rev)
            .filter(|(id, _)| !id.is_empty() && identity == *id);
        let new = original.filter(|_| !included.contains(&rev));
        let bytes = size(&row)? + 1;
        let labels = new.map(|(_, f)| size(f)).transpose()?.unwrap_or_default();
        if exceeds(used + bytes + labels + 1, budget, detail, out.len()) {
            next = true;
            break;
        }
        row["form"] = json!(form_state(original.is_some(), bytes + labels));
        if let Some((_, f)) = new.filter(|_| row["form"] == "kept") {
            included.insert(rev);
            forms.push(f.clone());
            used += labels + 1;
        }
        used += bytes;
        out.push(row)
    }
    // The common pager consumes one lookahead row to seal the next offset.
    if next && !detail {
        out.push(Value::Null)
    }
    Ok(Section {
        rows: out,
        meta: json!({"forms":forms}),
    })
}

fn exceeds(total: usize, budget: usize, detail: bool, count: usize) -> bool {
    total > budget && (detail || count > 0)
}

fn form_state(kept: bool, bytes: usize) -> &'static str {
    match (kept, bytes > checklist_domain::protocol::PAGE_BYTES - 8192) {
        (false, _) => "not_kept",
        (true, true) => "too_large",
        (true, false) => "kept",
    }
}
