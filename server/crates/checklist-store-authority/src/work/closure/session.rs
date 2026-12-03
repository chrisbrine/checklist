use super::*;
pub(super) struct Basis<'a> {
    pub label: &'static str,
    pub registry: &'a str,
    pub replacement: Option<&'a str>,
}
pub(super) type Binding = (i64, String, Value, bool);
pub(super) fn evidence<'a>(proof: &NativeClosure<'a>) -> Result<Basis<'a>> {
    let (basis, registry, replacement) = match proof.basis {
        ClosureBasis::ProcessAndRegistry { registry_state }
            if matches!(registry_state, "absent" | "replaced") =>
        {
            ("process_and_registry", registry_state, None)
        }
        ClosureBasis::CodexAppRestart { replacement_domain }
            if proof.provider == "codex"
                && replacement_domain.starts_with("codex:")
                && replacement_domain != proof.domain =>
        {
            (
                "codex_app_host_restart",
                "not_applicable",
                Some(replacement_domain),
            )
        }
        _ => return Err(Fault::code("NATIVE_CLOSURE_UNPROVEN")),
    };
    if proof.generation < 1 || !matches!(proof.process_state, "gone" | "replaced") {
        return Err(Fault::code("NATIVE_CLOSURE_UNPROVEN"));
    }

    Ok(Basis {
        label: basis,
        registry,
        replacement,
    })
}
pub(super) async fn binding(db: &mut PgConnection, proof: &NativeClosure<'_>) -> Result<Binding> {
    // Serialize the exact native generation and respect owner disconnect.
    let prior: Option<(i64, String, Value, bool)> = sqlx::query_as(
        "SELECT s.authorization_generation::bigint,s.state,s.details::jsonb,i.revoked_at IS NOT NULL
         FROM checklist.issuer_bindings i JOIN checklist.sessions s ON s.id=i.id
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         WHERE s.id=$1 AND s.native_installation=$2 AND s.provider=$3 AND b.attestation->>'binding_scope'=$4
         AND i.generation=s.authorization_generation AND i.kind='agent_session'
         AND b.attestation->'roles' ? 'worker' FOR UPDATE OF i,s",
    ).bind(proof.session).bind(proof.installation).bind(proof.provider).bind(proof.domain)
      .fetch_optional(&mut *db).await?;
    let binding = prior.ok_or_else(|| Fault::code("RECIPIENT_CHANGED"))?;

    Ok(binding)
}
pub(super) async fn fences(
    db: &mut PgConnection,
    prepared: &PreparedClosure,
    proof: &NativeClosure<'_>,
) -> Result<BTreeSet<String>> {
    let projects = project_set(db, proof).await?;
    if !projects.contains(proof.project)
        || !projects.is_subset(&prepared.fences.projects)
        || !storage_set(db, proof)
            .await?
            .is_subset(&prepared.fences.storage)
    {
        return Err(retry_discovery(db).await);
    }

    Ok(projects)
}
pub(super) fn reference(
    proof: &NativeClosure<'_>,
    basis: &Basis<'_>,
    binding: &Binding,
) -> Result<(bool, String)> {
    let (current, state, details, _) = binding;
    let basis = basis.label;
    let first = state != "ended";
    let reference = if first {
        if *current != proof.generation {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
        new_id()
    } else {
        if details["native_closure_old_generation"] != proof.generation
            || details["native_closure_basis"] != basis
        {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
        details["native_closure_ref"]
            .as_str()
            .ok_or(Error::Conflict)?
            .to_string()
    };

    Ok((first, reference))
}
pub(super) fn actor() -> Actor {
    Actor {
        principal: "checklist-native-lifecycle".into(),
        issuer: String::new(),
        generation: 0,
        proof: None,
        key_version: 0,
        command_id: String::new(),
    }
}
pub(super) async fn end(
    db: &mut PgConnection,
    proof: &NativeClosure<'_>,
    binding: &Binding,
    basis: &Basis<'_>,
    reference: &str,
    actor: &Actor,
) -> Result<Vec<EventDraft>> {
    let (current, state, details, already_revoked) = binding;
    let (current, already_revoked, basis) = (*current, *already_revoked, basis.label);
    let mut events = Vec::new();
    sqlx::query(
            "UPDATE checklist.issuer_bindings SET generation=generation+1 WHERE id=$1 AND generation=$2",
        ).bind(proof.session).bind(current).execute(&mut *db).await?;
    let next = json!({"native_closure_ref":reference,"native_closure_old_generation":current,
            "native_closure_basis":basis,"owner_revoked":already_revoked || state == "revoked" || details["owner_revoked"] == true});
    sqlx::query(
            "UPDATE checklist.sessions SET authorization_generation=authorization_generation+1,
             state='ended',ended_at=statement_timestamp(),revision=revision+1,details=details || $2::jsonb WHERE id=$1",
        ).bind(proof.session).bind(next).execute(&mut *db).await?;
    sqlx::query(
            "UPDATE checklist.session_projects SET status='ended' WHERE session_id=$1 AND generation=$2",
        ).bind(proof.session).bind(current).execute(&mut *db).await?;
    // Retain queued/unknown outcomes for the old generation. Generation
    // checks prohibit their pickup or acknowledgment by a successor.
    events.push(actor.event(
        proof.project,
        (proof.session, "session"),
        "native_session_closed",
        current + 1,
        json!({"observation_ref":reference}),
    ));

    Ok(events)
}
pub(super) async fn end_triages(
    db: &mut PgConnection,
    proof: &NativeClosure<'_>,
    actor: &Actor,
) -> Result<Vec<EventDraft>> {
    let mut events = Vec::new();
    let triage_fences = triages::lock_session_work(db, proof.session, None).await?;
    events.extend(
        triages::reconcile_session_authority(
            db,
            &triage_fences,
            triages::WorkAttribution {
                principal: &actor.principal,
                session: None,
                owner_proof: None,
            },
            triages::SessionAuthorityChange::IssuerRevoked,
        )
        .await?,
    );

    Ok(events)
}
