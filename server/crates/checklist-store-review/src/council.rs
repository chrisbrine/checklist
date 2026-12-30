//! Bind each pinned role to a verified original report publication.
use crate::claim;
use crate::evidence_attachment::{self, AttachmentScope};
use checklist_council as council;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

type Result<T> = std::result::Result<T, Fault>;

pub fn invalid(expected: &str) -> Fault {
    let details = json!({"field":"council","expected":expected});
    Fault::Rule("INVALID_INPUT", details)
}

pub struct Submission<'a> {
    pub scope: AttachmentScope<'a>,
    pub policy: &'a Value,
    pub ticket: &'a Value,
    pub attempt: &'a Value,
    pub contributors: &'a [Value],
}

pub async fn verify(db: &mut PgConnection, ctx: Submission<'_>, ev: &mut Value) -> Result<()> {
    let round = &ctx.attempt["council"];
    let required = council::requirement(ctx.ticket);
    if round.is_null() && required.is_none() && ev.get("council").is_none() {
        return Ok(());
    }
    let results = council::results(ctx.ticket, round, ev).map_err(invalid)?;
    let mut identities = ctx.contributors.to_vec();
    let mut verified = Vec::new();
    for report in results {
        let identity = reporter(db, &ctx, &report, &identities).await?;
        let mut record = report.row.clone();
        record["session_id"] = identity["session_id"].clone();
        identities.push(identity);
        verified.push(record);
    }
    ev["council"] = round.clone();
    ev["council"]["results"] = json!(verified);
    Ok(())
}

async fn reporter(
    db: &mut PgConnection,
    ctx: &Submission<'_>,
    report: &council::Report<'_>,
    identities: &[Value],
) -> Result<Value> {
    let scope = ctx.scope;
    let id = report.artifact_id;
    let published = evidence_attachment::original_publication(db, scope, id, &report.row["sha256"])
        .await?
        .ok_or_else(|| invalid("original managed report by an enrolled reviewer"))?;
    let session = &published.session;
    let binding = claim::lookup(db, scope.project, session, scope.write)
        .await?
        .ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
    if binding.provider != report.provider
        || binding.principal != published.principal
        || !claim::allowed(ctx.policy, &binding, true)
    {
        return Err(Fault::code("POLICY_DENIED"));
    }
    if published.description.as_deref() != Some(&report.description) {
        return Err(invalid("description matching the round, role and outcome"));
    }
    let author = &binding.principal;
    let seen = json!(identities);
    let issuer = Some(session.as_str());
    if claim::contributor(db, scope.project, None, author, issuer, &seen).await? {
        return Err(Fault::code("REVIEW_INDEPENDENCE"));
    }
    Ok(json!({"principal":author,"session_id":session}))
}
