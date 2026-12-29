//! Batched managed and external-reference attachment verification (CL-1006).

use crate::{
    evidence_attachment::{Attachment, AttachmentScope, ReviewerReportScope},
    evidence_target::check_decision_ref,
    helpers::{check_ref_object, text_field},
    rubric::check_source_ref,
    validation::{array, exact_sha},
};
use checklist_store_core::evidence_mismatch as em;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Uuid};
use std::collections::{BTreeSet, HashMap};

type ManagedRow = (String, String, Value, Uuid);
type ExternalRow = (String, String, Option<String>, bool, Value);
macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

#[derive(Default)]
pub struct PrefetchedAttachments {
    managed: HashMap<String, Vec<(String, Value, Uuid)>>,
    external: HashMap<String, (String, Option<String>, bool, Value)>,
    grants: HashMap<String, Vec<u8>>,
}

impl PrefetchedAttachments {
    pub async fn load(
        db: &mut PgConnection,
        s: AttachmentScope<'_>,
        ids: &[&str],
    ) -> Result<Self, Fault> {
        let uniq: Vec<&str> = BTreeSet::from_iter(ids.iter().copied())
            .into_iter()
            .collect();
        if uniq.is_empty() {
            return Ok(Self::default());
        }
        let msql = if s.write {
            include_str!("managed_many_lock.sql")
        } else {
            include_str!("managed_many.sql")
        };
        let mut out = Self::default();
        let q = sqlx::query_as::<_, ManagedRow>(msql);
        for (id, sha, d, oid) in binds!(q, s.project, s.task, &uniq)
            .fetch_all(&mut *db)
            .await?
        {
            out.managed.entry(id).or_default().push((sha, d, oid));
        }
        let miss: Vec<&str> = uniq
            .into_iter()
            .filter(|i| !out.managed.contains_key(*i))
            .collect();
        if !miss.is_empty() {
            out.load_externals(db, s, &miss).await?;
        }
        Ok(out)
    }

    async fn load_externals(
        &mut self,
        db: &mut PgConnection,
        s: AttachmentScope<'_>,
        miss: &[&str],
    ) -> Result<(), Fault> {
        let esql = if s.write {
            include_str!("external_many_lock.sql")
        } else {
            include_str!("external_many.sql")
        };
        let q = sqlx::query_as::<_, ExternalRow>(esql);
        let rows = binds!(q, s.project, s.task, miss)
            .fetch_all(&mut *db)
            .await?;
        let ws: BTreeSet<String> = rows
            .iter()
            .filter_map(|(_, _, _, _, d)| d["workspace_reference"]["workspace_id"].as_str())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect();
        self.external
            .extend(rows.into_iter().map(|(i, a, h, u, d)| (i, (a, h, u, d))));
        if !ws.is_empty() {
            let list: Vec<String> = ws.into_iter().collect();
            let sql = "SELECT w.id::text, w.root_fingerprint::bytea FROM checklist.workspace_grants w \
                       WHERE w.project_id=$1 AND w.id=ANY($2::text[]) AND w.revoked_at IS NULL";
            let q = sqlx::query_as::<_, (String, Vec<u8>)>(sql);
            self.grants = binds!(q, s.project, &list)
                .fetch_all(&mut *db)
                .await?
                .into_iter()
                .collect();
        }
        Ok(())
    }

    fn find_managed(&self, id: &str, hash: &str) -> Option<Value> {
        let list = self.managed.get(id)?;
        list.iter().find_map(|(s, d, o)| {
            let oid = o.to_string();
            checklist_domain::review_findings::managed_row_matches((s, d, &oid), hash)
                .then(|| d.clone())
        })
    }

    pub fn resolve(&self, id: &str, sha: &Value) -> Result<Attachment, Fault> {
        let hash = exact_sha(sha).map_err(Fault::code)?;
        if let Some(d) = self.find_managed(id, hash) {
            return Ok(Attachment { details: d });
        }
        let stale = |(r, e, a, n)| Fault::stale_evidence(r, e, a, n);
        let (ws, fp, d) = em::check_external_row(self.external.get(id), id, hash).map_err(stale)?;
        if self.grants.get(ws).map(Vec::as_slice) != Some(fp.as_bytes()) {
            return Err(stale(em::inactive_workspace_grant_stale(id, hash, ws)));
        }
        Ok(Attachment { details: d.clone() })
    }

    pub fn check_refs(
        &self,
        rows: &[Value],
        principal: &str,
        session: &str,
    ) -> Result<bool, Fault> {
        rows.iter().try_fold(false, |acc, row| {
            check_ref_object(row)?;
            let e = self.resolve(text_field(row, "artifact_id", 512)?, &row["sha256"])?;
            Ok(acc
                || (e.details["author"] == principal && e.details["author_session_id"] == session))
        })
    }

    fn check_one_selected(
        &self,
        man: &str,
        ev: &Value,
        r: &Value,
        (p, s): (&str, &str),
    ) -> Result<bool, Fault> {
        check_ref_object(r)?;
        if r.get("decision_sha256").is_some() {
            return check_decision_ref(ev, man, r).map(|()| false);
        }
        if r.get("source_capture_id").is_some() {
            return check_source_ref(ev, r).map(|()| false);
        }
        let e = self.resolve(text_field(r, "artifact_id", 512)?, &r["sha256"])?;
        Ok(e.details["author"] == p && e.details["author_session_id"] == s)
    }

    pub fn selected_refs(
        &self,
        man: &str,
        ev: &Value,
        rows: &[Value],
        who: (&str, &str),
    ) -> Result<bool, Fault> {
        rows.iter().try_fold(false, |acc, r| {
            let authored = self.check_one_selected(man, ev, r, who)?;
            Ok(acc || authored)
        })
    }

    pub fn verify_reviewer_report(
        &self,
        c: ReviewerReportScope<'_>,
        r: &Value,
    ) -> Result<(), Fault> {
        let miss = |id| {
            Fault::Rule(
                "REVIEW_TARGET_MISMATCH",
                em::missing_attachment_details(id, c.manifest),
            )
        };
        let aid = r
            .as_str()
            .or_else(|| r["artifact_id"].as_str())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| miss(None))?;
        let sha = r.get("sha256").ok_or_else(|| miss(Some(aid)))?;
        let e = self.resolve(aid, sha).map_err(|err| match err {
            Fault::Store(s) => Fault::Store(s),
            Fault::Rule(..) => miss(Some(aid)),
        })?;
        if !em::is_owned_reviewer_report(&e.details, c.manifest, c.principal, c.session) {
            let det = em::non_target_attachment_details(aid, &e.details, c.manifest);
            return Err(Fault::Rule("REVIEW_TARGET_MISMATCH", det));
        }
        Ok(())
    }

    fn check_one_finding_ref(
        &self,
        c: ReviewerReportScope<'_>,
        target: &Value,
        arts: &[Value],
        r: &Value,
    ) -> Result<(), Fault> {
        if r.get("decision_sha256").is_some() {
            return check_decision_ref(target, c.manifest, r);
        }
        let out = em::check_finding_non_report_ref(c.manifest, target, arts, r)
            .map_err(|(k, d)| Fault::Rule(k, d))?;
        if matches!(out, em::FindingRefOutcome::NeedsReviewerReport) {
            self.verify_reviewer_report(c, r)?;
        }
        Ok(())
    }

    pub fn check_finding_evidence(
        &self,
        c: ReviewerReportScope<'_>,
        target: &Value,
        refs: &[Value],
    ) -> Result<(), Fault> {
        if refs.is_empty() {
            let exp = json!({"manifest_id": c.manifest, "minimum_refs": 1});
            return Err(Fault::stale_evidence(
                "finding_refs_missing",
                exp,
                json!({"refs": 0}),
                "Cite evidence from the current review target.",
            ));
        }
        let arts = array(target, "artifact_refs", 1_000).map_err(Fault::code)?;
        for r in refs {
            self.check_one_finding_ref(c, target, arts, r)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_refs_validates_trailing_entries_after_reviewer_authored_ref() {
        let sha = "a".repeat(64);
        let other = "b".repeat(64);
        let mut loaded = PrefetchedAttachments::default();
        let meta = json!({"author": "rev-p", "author_session_id": "rev-s"});
        loaded
            .managed
            .insert("att-ok".into(), vec![(sha.clone(), meta, Uuid::nil())]);
        let good = json!({"artifact_id": "att-ok", "sha256": sha});
        let ev = json!({"kind": "decision"});
        let who = ("rev-p", "rev-s");

        assert!(
            loaded
                .selected_refs("m1", &ev, std::slice::from_ref(&good), who)
                .unwrap()
        );
        let cases = [
            (json!("not-an-object"), "INVALID_INPUT"),
            (json!({"artifact_id": "", "sha256": other}), "INVALID_INPUT"),
            (
                json!({"artifact_id": "att-ok", "sha256": other}),
                "EVIDENCE_STALE",
            ),
            (
                json!({"artifact_id": "att-missing", "sha256": other}),
                "EVIDENCE_STALE",
            ),
        ];
        for (bad, want) in cases {
            let err = loaded
                .selected_refs("m1", &ev, &[good.clone(), bad], who)
                .unwrap_err();
            assert!(
                matches!(err, Fault::Rule(code, _) if code == want),
                "expected {want}, got {err:?}"
            );
        }
    }
}
