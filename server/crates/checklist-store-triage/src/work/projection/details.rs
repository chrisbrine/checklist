use super::*;
pub(super) async fn orchestration(
    db: &mut PgConnection,
    p: &str,
    triage: &str,
    result: &mut Value,
) -> Result<(), Fault> {
    let orchestration: Option<(Value, bool)> = sqlx::query_as(
            "SELECT (o.details - 'execution_domain_digest'::text) || jsonb_strip_nulls(jsonb_build_object(
                'id',o.id,'session_id',o.session_id,'revision',o.revision,'started_at',o.started_at,
                'finished_at',o.ended_at,'previous_orchestration_id',o.prior_id,'state',o.state,
                'session_authorization_generation',COALESCE(o.details->>'binding_generation',o.authorization_generation::text),
                'provider',s.provider)), COALESCE(o.ended_at IS NULL AND o.state='active' AND s.state IN ('active','connected') AND s.ended_at IS NULL
                AND s.authorization_generation=o.authorization_generation AND sp.status='active'
                AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
                AND g.revoked_at IS NULL AND g.issuer_id IS NOT NULL,false)
             FROM checklist.triage_orchestrations o JOIN checklist.sessions s ON s.id=o.session_id
             LEFT JOIN checklist.session_projects sp ON sp.project_id=o.project_id AND sp.session_id=o.session_id
             LEFT JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=o.session_id
             WHERE o.project_id=$1 AND o.triage_id=$2 ORDER BY (o.ended_at IS NULL) DESC,o.started_at DESC,o.id DESC LIMIT 1",
        ).bind(p).bind(triage).fetch_optional(&mut *db).await?;
    let mut active = false;
    result["orchestrator"] = Value::Null;
    if let Some((orchestration, current)) = orchestration {
        if orchestration["state"] == "active" {
            active = true;
            result["orchestrator"] = json!({"session_id":orchestration["session_id"],"orchestration_id":orchestration["id"],
                    "provider":orchestration["provider"],"actor_display":orchestration["actor_display"],"started_at":orchestration["started_at"]});
            result["orchestration_connection"] = json!(if current {
                "current"
            } else {
                "recovery_required"
            });
        }
        result["orchestration"] = orchestration;
    }
    result["plan"] = json!(!active);
    Ok(())
}
pub(super) async fn members(
    db: &mut PgConnection,
    p: &str,
    triage: &str,
    result: &mut Value,
) -> Result<(), Fault> {
    let members: Vec<Member> = sqlx::query_as(
            "SELECT m.task_id::text AS task, jsonb_strip_nulls(jsonb_build_object(
               'task_id',m.task_id,'membership_id',m.id,'joined_at',m.joined_at,'join_reason',m.details->>'join_reason',
               'return_triage_id',m.details->>'return_triage_id',
               'updated_at',COALESCE(m.details->'updated_at',to_jsonb(m.joined_at)))) AS data,
               t.status_id::text AS status,s.category,s.name,COALESCE(t.active_attempt_id IS NOT NULL OR s.category='active',false) AS active
             FROM checklist.triage_memberships m JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
             LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
             WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL ORDER BY m.joined_at,m.id",
        ).bind(p).bind(triage).fetch_all(&mut *db).await?;
    let counts = members.iter().fold(BTreeMap::new(), |mut counts, member| {
        *counts
            .entry(member.category.as_deref().unwrap_or("unknown"))
            .or_insert(0) += 1;
        counts
    });
    let (state, label, status_id, category) = status(&members)?;
    result["members"] = json!(
        members
            .iter()
            .map(|member| &member.data)
            .collect::<Vec<_>>()
    );
    result["task_ids"] = json!(
        members
            .iter()
            .map(|member| &member.task)
            .collect::<Vec<_>>()
    );
    result["member_count"] = json!(members.len());
    result["status_state"] = json!(state);
    result["status_id"] = json!(status_id);
    result["status_name"] = json!(label);
    result["status_category"] = json!(category);
    result["derived_status"] =
        json!({"kind":state,"label":label,"status_id":status_id,"member_count":members.len()});
    result["member_counts_by_status"] = json!(counts);
    result["active_navigation"] = json!(result["archived"] != true && !members.is_empty());
    result["active_attention"] = json!(
        result["archived"] != true && (result["plan"] == false || members.iter().any(|m| m.active))
    );
    Ok(())
}
fn status(members: &[Member]) -> Result<(&str, &str, Option<&str>, &str), Error> {
    let statuses = members
        .iter()
        .filter_map(|m| m.status.as_deref())
        .collect::<BTreeSet<_>>();
    Ok(if members.is_empty() {
        ("empty", "Empty", None, "empty")
    } else if statuses.len() == 1 {
        let first = members
            .iter()
            .find(|m| m.status.is_some())
            .ok_or(Error::Conflict)?;
        (
            "uniform",
            first.name.as_deref().unwrap_or("Unknown"),
            first.status.as_deref(),
            first.category.as_deref().unwrap_or("unknown"),
        )
    } else {
        ("mixed", "Mixed", None, "mixed")
    })
}
pub(super) async fn history(
    db: &mut PgConnection,
    p: &str,
    triage: &str,
    result: &mut Value,
    wants: &impl Fn(&str) -> bool,
) -> Result<(), Fault> {
    if wants("membership_history") {
        let history: Vec<Value> = sqlx::query_scalar(
            "SELECT m.details || jsonb_build_object('id',m.id,'project_id',m.project_id,'triage_id',m.triage_id,
              'task_id',m.task_id,'actor',m.actor,'revision',m.revision,'joined_at',m.joined_at,
              'exit',CASE WHEN m.exited_at IS NOT NULL THEN COALESCE(m.details->'exit','{}'::jsonb) ||
                jsonb_build_object('id',m.exit_id,'reason',m.exit_reason,'exited_at',m.exited_at) END)
             FROM checklist.triage_memberships m WHERE m.project_id=$1 AND m.triage_id=$2
             ORDER BY m.joined_at,m.id",
        ).bind(p).bind(triage).fetch_all(&mut *db).await?;
        result["membership_history"] = json!(history);
    }
    if wants("batches") {
        let batches: Vec<Value> = sqlx::query_scalar(
            "SELECT b.details || jsonb_build_object('batch_id',b.id,'phase',b.phase,'triage_revision',b.triage_revision,
                'policy_revision',b.policy_revision,'created_at',b.created_at,'digest',encode(b.digest,'hex'),
                'task_ids',COALESCE((SELECT jsonb_agg(m.task_id ORDER BY m.ordinal) FROM checklist.batch_members m
                  WHERE m.project_id=b.project_id AND m.batch_id=b.id),'[]'::jsonb))
             FROM checklist.batches b WHERE b.project_id=$1 AND b.triage_id=$2 ORDER BY b.created_at,b.id",
        ).bind(p).bind(triage).fetch_all(&mut *db).await?;
        result["batches"] = json!(batches);
    }
    Ok(())
}
