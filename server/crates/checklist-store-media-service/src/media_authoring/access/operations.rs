use super::*;

impl AuthoringAccess<'_> {
    /// Uses the shared operation runner's captured issuer, grant, and verified proof.
    pub async fn apply_media_operation(
        &self,
        db: &mut PgConnection,
        operation: (Method, &Value),
        scope: Scope<'_>,
        subject: &Subject,
        actor: Actor,
    ) -> Result<TransactionWork<Terminal>, Error> {
        let (method, args) = operation;
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let grant = scope.grant_generation().ok_or(Error::InvalidInput)?;
        let mut auth = self.media_binding(subject, project, grant);
        auth.proof = actor.proof;
        apply(db, method, project, args, &auth, &actor.command_id).await
    }
}

pub(super) async fn submit(
    db: &mut PgConnection,
    mut input: Input,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    if Method::operation(input.method.name()).is_some() {
        let intent = json!({"args":input.args,"owner_proof_id":input.auth.proof});
        let bytes = serde_json::to_vec(&intent).map_err(|_| Error::InvalidInput)?;
        // The fixed operation envelope belongs in the shared inline intent.
        let error = if input.method.validate(&input.args).is_err()
            || bytes.windows(6).any(|part| part == b"\\u0000")
        {
            Some("INVALID_INPUT")
        } else if bytes.len() > 128 * 1024 {
            Some("RESULT_TOO_LARGE")
        } else {
            None
        };
        let outcome = match error {
            Some(code) => CommandOutcome::Complete(Terminal::Failure {
                code: code.into(),
                body: None,
            }),
            None => CommandOutcome::Queue {
                intent: ReceiptBody::Inline(intent),
            },
        };
        return Ok(TransactionWork::new(outcome));
    }
    // Admission rechecks authorization in this same transaction. Bind the token
    // to that grant generation, including a concurrent valid re-enrollment.
    let grant: i64 = if input.auth.owner && checklist_store_core::current_browser_owner().is_some()
    {
        sqlx::query_scalar("SELECT 1::bigint FROM checklist.projects WHERE id=$1 FOR SHARE")
            .bind(&input.project)
            .fetch_one(&mut *db)
            .await?
    } else {
        sqlx::query_scalar(
            "SELECT generation::bigint FROM checklist.project_grants
             WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR SHARE",
        )
        .bind(&input.project)
        .bind(&input.auth.issuer)
        .fetch_one(&mut *db)
        .await?
    };
    input.auth.binding["grant"] = json!(grant);
    let work = apply(
        db,
        input.method,
        &input.project,
        &input.args,
        &input.auth,
        &input.command_id,
    )
    .await?;
    Ok(TransactionWork {
        outcome: CommandOutcome::Complete(work.outcome),
        events: work.events,
        wake_jobs: work.wake_jobs,
        protected_refcount: work.protected_refcount,
    })
}

async fn apply(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    command_id: &str,
) -> Result<TransactionWork<Terminal>, Error> {
    let mut event = None;
    if let Err(fault) = crate::required::authoring(method, args) {
        return key_fault_work(fault);
    }
    let resolved = match checklist_store_projects::keys::resolve_args(db, project, args).await {
        Ok(resolved) => resolved,
        Err(fault) => return key_fault_work(fault),
    };
    let terminal = match media::execute(db, method, project, &resolved, auth).await {
        Ok(data) => {
            let family = if method.name().starts_with("media_type_") {
                media::TYPE
            } else if method.name().starts_with("media_item_") {
                media::ITEM
            } else {
                media::ROUND
            };
            if let (Some(id), Some(revision)) = (data["id"].as_str(), data["revision"].as_i64()) {
                let actor = Actor {
                    principal: auth.principal.clone(),
                    issuer: auth.issuer.clone(),
                    generation: auth.binding["generation"].as_i64().ok_or(Error::Conflict)?,
                    key_version: i32::try_from(
                        auth.binding["key_version"]
                            .as_i64()
                            .ok_or(Error::Conflict)?,
                    )
                    .map_err(|_| Error::Conflict)?,
                    proof: auth.proof,
                    command_id: command_id.into(),
                };
                event =
                    Some(actor.event(project, (id, family), method.name(), revision, json!({})));
            }
            Terminal::Success(body_for_storage(db, &data).await?)
        }
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Auth(error)) => return Err(error.into()),
    };
    let mut work = TransactionWork::new(terminal);
    work.events.extend(event);
    Ok(work)
}

fn key_fault_work(fault: checklist_store_projects::Fault) -> Result<TransactionWork<Terminal>, Error> {
    match fault {
        checklist_store_projects::Fault::Rule(code, details) => {
            Ok(TransactionWork::new(Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            }))
        }
        checklist_store_projects::Fault::Store(error) => Err(error),
    }
}
