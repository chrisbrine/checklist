mod failure;
use failure::project_id;
pub use failure::{FileScopeFailure, preflight};

use crate::{
    Error,
    command::{Admission, COMMAND_ADMISSION},
    mcp::{intent::ToolIntent, request_body, tool_error},
    source::{FileScopeCommand, SourceCapture},
};
use checklist_domain::{
    authority::{
        BatchClaimScope, FILE_SCOPE_PROOF_META, FileScopeLookup, RequestedFile, TransferClaimScope,
    },
    identity::identifier_valid,
    json_input::mcp::MAX_MCP_REQUEST_BYTES,
};
use serde_json::{Map, Value};
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, timeout_at};

const PROOF_REPLY_MARGIN: Duration = Duration::from_millis(250);

fn proof_deadline(deadline: Instant) -> Instant {
    let now = Instant::now();
    let remaining = deadline.saturating_duration_since(now);
    let margin = (remaining / 4).min(PROOF_REPLY_MARGIN);
    deadline.checked_sub(margin).unwrap_or(now)
}

pub fn add_metadata(
    id: &Value,
    params: &mut Value,
    admission: &Admission,
    proof: Option<&Value>,
) -> Result<bool, Error> {
    params["_meta"][COMMAND_ADMISSION] = serde_json::json!(admission.proof());
    let Some(proof) = proof else {
        return Ok(true);
    };
    params["_meta"][FILE_SCOPE_PROOF_META] = proof.clone();
    let body = request_body(id, "tools/call", params)?;
    let bytes = serde_json::to_vec(&body).map_err(|_| Error::Invalid("invalid MCP scope proof"))?;
    Ok(bytes.len() <= MAX_MCP_REQUEST_BYTES)
}

pub fn preflight_intent(
    id: &Value,
    intent: &ToolIntent,
    source: bool,
    bound: Option<&str>,
) -> Result<Vec<RequestedFile>, Value> {
    if intent.prior_id.is_some() {
        return Ok(Vec::new());
    }
    let files = requested(&intent.name, &intent.logical_args)
        .map_err(|code| tool_error(id.clone(), code, "Invalid file scopes", None))?;
    preflight(
        &intent.name,
        &intent.logical_args,
        source,
        bound,
        !files.is_empty(),
    )
    .map_err(|err| err.reply(id))?;
    Ok(files)
}

pub fn admission_scope(
    method: &str,
    args: &Map<String, Value>,
    verify_files: bool,
) -> Result<Option<FileScopeLookup>, Error> {
    if !verify_files {
        return Ok(None);
    }
    let get = |field| args.get(field).and_then(Value::as_str).map(str::to_owned);
    match method {
        "batch_claim" => Ok(Some(FileScopeLookup::Batch(BatchClaimScope {
            project_id: get("project_id").ok_or(Error::Invalid("missing project_id"))?,
            batch_id: get("batch_id").ok_or(Error::Invalid("missing batch_id"))?,
        }))),
        "work_handoff_accept" | "work_child_accept" => {
            let child = method == "work_child_accept";
            let field = if child { "delegation_id" } else { "offer_id" };
            let (Some(project_id), Some(target_id)) = (get("project_id"), get(field)) else {
                return Ok(None);
            };
            if !identifier_valid(&project_id) || !identifier_valid(&target_id) {
                return Ok(None);
            }
            let scope = if child {
                TransferClaimScope::Delegation {
                    project_id,
                    target_id,
                }
            } else {
                TransferClaimScope::Handoff {
                    project_id,
                    target_id,
                }
            };
            Ok(Some(FileScopeLookup::Transfer(scope)))
        }
        _ => Ok(None),
    }
}

pub async fn prepare(
    (method, mut arguments): (&str, Map<String, Value>),
    admission: &mut Admission,
    source: Option<&Arc<dyn SourceCapture>>,
    bound_project: Option<&str>,
    mut files: Vec<RequestedFile>,
    deadline: Instant,
) -> Result<Option<Value>, FileScopeFailure> {
    if method == "batch_claim" {
        files = admission
            .frozen_file_scopes
            .take()
            .ok_or_else(FileScopeFailure::binding)?;
    } else if matches!(method, "work_handoff_accept" | "work_child_accept") {
        files = admission.frozen_file_scopes.take().unwrap_or_default();
    }
    if files.is_empty() {
        return Ok(None);
    }
    preflight(method, &arguments, source.is_some(), bound_project, true)?;
    let source = source.cloned().ok_or_else(FileScopeFailure::verification)?;
    let project = project_id(&arguments)?.to_owned();
    arguments.remove("project_id");
    let method = method.to_owned();
    let command = admission.command_id;
    let binding = admission
        .file_scope_binding
        .clone()
        .ok_or_else(FileScopeFailure::binding)?;
    let admission = admission.proof().to_owned();
    let verify_deadline = proof_deadline(deadline);
    let result = timeout_at(
        verify_deadline,
        tokio::task::spawn_blocking(move || {
            source.prove_file_scopes(
                FileScopeCommand {
                    method: &method,
                    project: &project,
                    command,
                    admission: &admission,
                    arguments: &arguments,
                    binding: &binding,
                    deadline: verify_deadline,
                },
                &files,
            )
        }),
    )
    .await;
    let proof = result
        .map_err(|_| FileScopeFailure::timeout())?
        .map_err(|_| FileScopeFailure::verification())?
        .map_err(|error| FileScopeFailure::local(&error.to_string()))?;
    serde_json::to_value(proof)
        .map(Some)
        .map_err(|_| FileScopeFailure::verification())
}

fn requested(method: &str, args: &Map<String, Value>) -> Result<Vec<RequestedFile>, &'static str> {
    match method {
        "batch_prepare" => args
            .get("tasks")
            .and_then(Value::as_array)
            .ok_or("INVALID_INPUT")?
            .iter()
            .filter_map(|task| task.get("file_scopes"))
            .try_fold(Vec::new(), |mut files, value| {
                files.extend(RequestedFile::parse_list(value)?);
                Ok(files)
            }),
        "batch_claim" | "work_handoff_accept" | "work_child_accept" => Ok(Vec::new()),
        _ => args
            .get("file_scopes")
            .map_or_else(|| Ok(Vec::new()), RequestedFile::parse_list),
    }
}

#[test]
fn file_scope_wire_budget_includes_resolved_paths() {
    use checklist_domain::authority::{FILE_SCOPE_LIMIT, PATH_BYTE_LIMIT};
    use serde_json::json;

    let admission: Admission = serde_json::from_value(json!({
        "command_id":uuid::Uuid::new_v4(),"command_admission":"v1.fixture",
    }))
    .unwrap();
    let path = "a".repeat(PATH_BYTE_LIMIT);
    let files = vec![json!({"path":path,"access":"write"}); FILE_SCOPE_LIMIT];
    let resolved =
        vec![json!({"canonical_key":path,"declared_path":path,"access":"write"}); FILE_SCOPE_LIMIT];
    let mut params = json!({"name":"work_claim","arguments":{"file_scopes":files}});
    let proof = json!({"report":{"files":resolved}});
    assert!(add_metadata(&json!(1), &mut params, &admission, Some(&proof)).unwrap());

    let proof = json!("a".repeat(MAX_MCP_REQUEST_BYTES));
    assert!(!add_metadata(&json!(1), &mut params, &admission, Some(&proof)).unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_domain::{authority::SignedFileScopes, identity::Digest};
    use serde_json::json;
    use std::{io, time::Duration};

    struct Refuse(&'static str, Duration);

    impl SourceCapture for Refuse {
        fn prove_file_scopes(
            &self,
            _: FileScopeCommand<'_>,
            _: &[RequestedFile],
        ) -> io::Result<SignedFileScopes> {
            std::thread::sleep(self.1);
            Err(io::Error::other(self.0))
        }
    }

    fn admission() -> Admission {
        serde_json::from_value(json!({
            "command_id":uuid::Uuid::new_v4(), "command_admission":"fixture",
            "file_scope_binding":{"session_id":"session","session_generation":1,
            "workspace_id":"workspace","workspace_revision":2,"root_fingerprint":Digest::hash(b"fixture")}
        })).unwrap()
    }

    fn arguments() -> Map<String, Value> {
        json!({"project_id":"primary","file_scopes":[{"path":"src","access":"write"}]})
            .as_object()
            .unwrap()
            .clone()
    }

    async fn refused(code: &'static str, admission: &mut Admission) -> FileScopeFailure {
        let (budget, delay) = if code == "slow" { (5, 50) } else { (2000, 0) };
        let source: Arc<dyn SourceCapture> = Arc::new(Refuse(code, Duration::from_millis(delay)));
        let files = requested("work_claim", &arguments()).unwrap();
        prepare(
            ("work_claim", arguments()),
            admission,
            Some(&source),
            Some("primary"),
            files,
            Instant::now() + Duration::from_millis(budget),
        )
        .await
        .unwrap_err()
    }

    #[tokio::test]
    async fn local_refusals_only_expose_recognized_reasons() {
        check_refusals().await;
    }

    async fn check_refusals() {
        for (code, reason) in [
            (
                "FILE_SCOPE_STORAGE_UNAVAILABLE",
                "storage_identity_unavailable",
            ),
            ("FILE_SCOPE_CASE_UNVERIFIED", "path_case_unverified"),
            ("FILE_SCOPE_OUTSIDE_WORKSPACE", "path_outside_workspace"),
            ("FILE_SCOPE_INVALID_PATH", "invalid_scope_path"),
            ("ROOT_MISMATCH", "workspace_root_mismatch"),
            ("CODEX_ROLLOUT_MISSING", "provider_thread_binding_changed"),
            (
                "SOURCE_SIGNER_ROTATING",
                "machine_credential_rotation_in_flight",
            ),
            (
                "SOURCE_SIGNER_CREDENTIALS_MISSING",
                "machine_credentials_missing",
            ),
            ("FILE_SCOPE_TIMEOUT", "verification_timed_out"),
            ("slow", "verification_timed_out"),
            ("os error at /private/host", "verification_failed"),
        ] {
            let failure = refused(code, &mut admission()).await;
            assert_eq!(failure.code, "FILE_ACCESS_REQUIRED");
            assert_eq!(failure.details["reason"], reason);
            assert!(failure.details["next_step"].is_string());
            assert!(!format!("{failure:?}").contains("/private/host"));
        }
    }

    #[tokio::test]
    async fn admissions_must_include_binding_and_frozen_requests() {
        let mut admission = admission();
        admission.file_scope_binding = None;
        let error = refused("unused", &mut admission).await;
        assert_eq!(error.details["reason"], "binding_unavailable");
        check_frozen(&mut admission, "binding_unavailable").await;
        admission.frozen_file_scopes = Some(requested("work_claim", &arguments()).unwrap());
        check_frozen(&mut admission, "workspace_not_bound").await;
    }

    async fn check_frozen(admission: &mut Admission, reason: &str) {
        let error = prepare(
            ("batch_claim", arguments()),
            admission,
            None,
            None,
            vec![],
            Instant::now(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.details["reason"], reason);
    }

    #[test]
    fn preflight_validates_project_only_for_reservations_or_batch_lookup() {
        let mut args = Map::new();
        assert!(preflight("work_claim", &args, false, None, false).is_ok());
        for value in [Value::Null, json!(1), json!("")] {
            args.insert("project_id".into(), value);
            let err = preflight("work_claim", &args, true, Some("primary"), true).unwrap_err();
            assert_eq!(err.code, "INVALID_INPUT");
        }
    }

    #[tokio::test]
    async fn transfer_accept_admission_and_empty_frozen_scopes() {
        let handoff = json!({"project_id": "primary", "offer_id": "offer-1"})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            admission_scope("work_handoff_accept", &handoff, true).unwrap(),
            Some(FileScopeLookup::Transfer(TransferClaimScope::Handoff {
                project_id: "primary".into(),
                target_id: "offer-1".into(),
            }))
        );
        assert_eq!(
            admission_scope("work_handoff_accept", &handoff, false).unwrap(),
            None
        );
        let child = json!({"project_id": "primary", "delegation_id": "del-1"})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            admission_scope("work_child_accept", &child, true).unwrap(),
            Some(FileScopeLookup::Transfer(TransferClaimScope::Delegation {
                project_id: "primary".into(),
                target_id: "del-1".into(),
            }))
        );
        let missing = Map::from_iter([("project_id".into(), json!("primary"))]);
        assert_eq!(
            admission_scope("work_handoff_accept", &missing, true).unwrap(),
            None
        );
        let mut adm = admission();
        adm.frozen_file_scopes = Some(Vec::new());
        assert_eq!(
            prepare(
                ("work_handoff_accept", handoff.clone()),
                &mut adm,
                None,
                None,
                vec![],
                Instant::now(),
            )
            .await
            .unwrap(),
            None
        );
        adm.frozen_file_scopes = Some(requested("work_claim", &arguments()).unwrap());
        let err = prepare(
            ("work_child_accept", child),
            &mut adm,
            None,
            None,
            vec![],
            Instant::now(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.details["reason"], "workspace_not_bound");
    }
}
