use super::*;

pub(super) struct Loaded {
    orchestrations: HashMap<String, (Value, bool)>,
    members: HashMap<String, Vec<Member>>,
    histories: HashMap<String, Vec<Value>>,
    batches: HashMap<String, Vec<Value>>,
}

pub(super) async fn fetch(
    db: &mut PgConnection,
    p: &str,
    triages: &[&str],
    sections: &Sections,
) -> Result<Loaded, Fault> {
    let orchestrations = if sections.orchestration {
        fetch_orchestrations(db, p, triages).await?
    } else {
        HashMap::new()
    };
    let members = if sections.members {
        fetch_members(db, p, triages).await?
    } else {
        HashMap::new()
    };
    let histories = if sections.history {
        fetch_histories(db, p, triages).await?
    } else {
        HashMap::new()
    };
    let batches = if sections.batches {
        fetch_batches(db, p, triages).await?
    } else {
        HashMap::new()
    };
    Ok(Loaded {
        orchestrations,
        members,
        histories,
        batches,
    })
}

async fn fetch_orchestrations(
    db: &mut PgConnection,
    p: &str,
    triages: &[&str],
) -> Result<HashMap<String, (Value, bool)>, Fault> {
    let rows: Vec<(String, Value, bool)> = sqlx::query_as(
        "SELECT DISTINCT ON (o.triage_id) o.triage_id::text,
            (o.details - 'execution_domain_digest'::text) || jsonb_strip_nulls(jsonb_build_object(
                'id',o.id,'session_id',o.session_id,'revision',o.revision,'started_at',o.started_at,
                'finished_at',o.ended_at,'previous_orchestration_id',o.prior_id,'state',o.state,
                'binding_generation',COALESCE((o.details->>'binding_generation')::bigint,o.authorization_generation::bigint),
                'authorization_generation',o.authorization_generation::bigint,
                'session_current_authorization_generation',s.authorization_generation::bigint,
                'session_authorization_generation',COALESCE(o.details->>'binding_generation',o.authorization_generation::text),
                'provider',s.provider)),
            COALESCE(o.ended_at IS NULL AND o.state='active' AND s.state IN ('active','connected') AND s.ended_at IS NULL
                AND s.authorization_generation=o.authorization_generation AND sp.status='active'
                AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
                AND g.revoked_at IS NULL AND g.issuer_id IS NOT NULL,false)
         FROM checklist.triage_orchestrations o JOIN checklist.sessions s ON s.id=o.session_id
         LEFT JOIN checklist.session_projects sp ON sp.project_id=o.project_id AND sp.session_id=o.session_id
         LEFT JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=o.session_id
         WHERE o.project_id=$1 AND o.triage_id=ANY($2::text[])
         ORDER BY o.triage_id,(o.ended_at IS NULL) DESC,o.started_at DESC,o.id DESC",
    )
    .bind(p)
    .bind(triages)
    .fetch_all(&mut *db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(triage, orch, current)| (triage, (orch, current)))
        .collect())
}

fn apply_orchestration(result: &mut Value, orchestration: Option<(Value, bool)>) {
    let mut active = false;
    result["orchestrator"] = Value::Null;
    if let Some((orchestration, current)) = orchestration {
        if orchestration["state"] == "active" {
            active = true;
            result["orchestrator"] = json!({
                "session_id": orchestration["session_id"],
                "orchestration_id": orchestration["id"],
                "provider": orchestration["provider"],
                "actor_display": orchestration["actor_display"],
                "started_at": orchestration["started_at"],
            });
            let connection = if current {
                "current"
            } else {
                "recovery_required"
            };
            result["orchestration_connection"] = json!(connection);
        }
        result["orchestration"] = orchestration;
    }
    result["plan"] = json!(!active);
}

async fn fetch_members(
    db: &mut PgConnection,
    p: &str,
    triages: &[&str],
) -> Result<HashMap<String, Vec<Member>>, Fault> {
    let rows: Vec<Member> = sqlx::query_as(
        "SELECT m.triage_id::text AS triage, m.task_id::text AS task, jsonb_strip_nulls(jsonb_build_object(
           'task_id',m.task_id,'membership_id',m.id,'joined_at',m.joined_at,'join_reason',m.details->>'join_reason',
           'return_triage_id',m.details->>'return_triage_id',
           'updated_at',COALESCE(m.details->'updated_at',to_jsonb(m.joined_at)))) AS data,
           t.status_id::text AS status,s.category,s.name,COALESCE(t.active_attempt_id IS NOT NULL OR s.category='active',false) AS active
         FROM checklist.triage_memberships m JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
         LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE m.project_id=$1 AND m.triage_id=ANY($2::text[]) AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
         ORDER BY m.triage_id,m.joined_at,m.id",
    )
    .bind(p)
    .bind(triages)
    .fetch_all(&mut *db)
    .await?;
    let mut grouped: HashMap<String, Vec<Member>> = HashMap::new();
    for member in rows {
        grouped
            .entry(member.triage.clone())
            .or_default()
            .push(member);
    }
    Ok(grouped)
}

fn apply_members(result: &mut Value, members: &[Member]) -> Result<(), Fault> {
    let counts = members.iter().fold(BTreeMap::new(), |mut counts, member| {
        *counts
            .entry(member.category.as_deref().unwrap_or("unknown"))
            .or_insert(0) += 1;
        counts
    });
    let (state, label, status_id, category) = status(members)?;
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

pub(super) fn apply_loaded(
    result: &mut Value,
    triage: &str,
    sections: &Sections,
    loaded: &mut Loaded,
) -> Result<(), Fault> {
    if sections.orchestration {
        apply_orchestration(result, loaded.orchestrations.remove(triage));
    }
    if sections.members {
        let members = loaded.members.remove(triage).unwrap_or_default();
        apply_members(result, &members)?;
    }
    if sections.history {
        result["membership_history"] = json!(loaded.histories.remove(triage).unwrap_or_default());
    }
    if sections.batches {
        result["batches"] = json!(loaded.batches.remove(triage).unwrap_or_default());
    }
    Ok(())
}

async fn fetch_histories(
    db: &mut PgConnection,
    p: &str,
    triages: &[&str],
) -> Result<HashMap<String, Vec<Value>>, Fault> {
    fetch_grouped_values(
        db,
        "SELECT m.triage_id::text,
          m.details || jsonb_build_object('id',m.id,'project_id',m.project_id,'triage_id',m.triage_id,
          'task_id',m.task_id,'actor',m.actor,'revision',m.revision,'joined_at',m.joined_at,
          'exit',CASE WHEN m.exited_at IS NOT NULL THEN COALESCE(m.details->'exit','{}'::jsonb) ||
            jsonb_build_object('id',m.exit_id,'reason',m.exit_reason,'exited_at',m.exited_at) END)
         FROM checklist.triage_memberships m
         WHERE m.project_id=$1 AND m.triage_id=ANY($2::text[])
         ORDER BY m.triage_id,m.joined_at,m.id",
        p,
        triages,
    )
    .await
}

async fn fetch_batches(
    db: &mut PgConnection,
    p: &str,
    triages: &[&str],
) -> Result<HashMap<String, Vec<Value>>, Fault> {
    fetch_grouped_values(
        db,
        "SELECT b.triage_id::text,
          b.details || jsonb_build_object('batch_id',b.id,'phase',b.phase,'triage_revision',b.triage_revision,
            'policy_revision',b.policy_revision,'created_at',b.created_at,'digest',encode(b.digest,'hex'),
            'task_ids',COALESCE((SELECT jsonb_agg(m.task_id ORDER BY m.ordinal) FROM checklist.batch_members m
              WHERE m.project_id=b.project_id AND m.batch_id=b.id),'[]'::jsonb))
         FROM checklist.batches b
         WHERE b.project_id=$1 AND b.triage_id=ANY($2::text[])
         ORDER BY b.triage_id,b.created_at,b.id",
        p,
        triages,
    )
    .await
}

async fn fetch_grouped_values(
    db: &mut PgConnection,
    sql: &'static str,
    p: &str,
    triages: &[&str],
) -> Result<HashMap<String, Vec<Value>>, Fault> {
    let rows: Vec<(String, Value)> = sqlx::query_as(sql)
        .bind(p)
        .bind(triages)
        .fetch_all(&mut *db)
        .await?;
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for (triage, item) in rows {
        grouped.entry(triage).or_default().push(item);
    }
    Ok(grouped)
}
