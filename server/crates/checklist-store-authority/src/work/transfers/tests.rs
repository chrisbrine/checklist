use super::*;
use checklist_domain::authority::{Access, FileScope, VerifiedHostFiles};

const STORAGE: &str = "fleet-ext4-0000000000000736";

fn binding(workspace: &str, revision: i64) -> Binding {
    Binding {
        session: "session-target".into(),
        principal: "session-target".into(),
        generation: 1,
        provider: "gemini".into(),
        installation: "inst".into(),
        domain: "gemini_container".into(),
        workspace: workspace.into(),
        workspace_revision: revision,
        root_fingerprint: vec![1; 32],
        roles: json!(["worker"]),
    }
}

fn source_attempt(workspace: &str, revision: i64) -> Attempt {
    Attempt {
        id: "att-source".into(),
        task: "task-1".into(),
        session: Some("session-source".into()),
        principal: Some("session-source".into()),
        generation: Some(1),
        incarnation: None,
        authority_epoch: None,
        token_verifier: None,
        phase: "implementation".into(),
        state: "active".into(),
        revision: 1,
        parent: None,
        request: None,
        manifest: None,
        gate: None,
        policy_revision: Some(1),
        details: json!({"workspace_id": workspace, "workspace_revision": revision}),
    }
}

fn file_scope(storage: &str, canonical: &str, declared: &str, access: Access) -> FileScope {
    FileScope {
        storage_id: storage.into(),
        canonical_path: canonical.into(),
        declared_path: declared.into(),
        access,
    }
}

fn verified_proof(workspace: &str, files: Vec<FileScope>) -> VerifiedFiles {
    VerifiedFiles::from_verified_host(VerifiedHostFiles {
        workspace: workspace.into(),
        workspace_revision: 1,
        root_fingerprint: [1; 32],
        session: "session-target".into(),
        generation: 1,
        storage: STORAGE,
        root: "/approved",
        files,
    })
    .unwrap()
}

#[test]
fn inherited_files_preserves_same_workspace_and_requires_proof_across_workspaces() {
    let source = source_attempt("ws-codex", 1);
    let initial = Scopes {
        files: vec![file_scope(
            STORAGE,
            "/approved/src/shared.rs",
            "/approved/src/shared.rs",
            Access::Write,
        )],
        lanes: Vec::new(),
    };

    let mut same_ws = initial.clone();
    assert!(inherited_files(&binding("ws-codex", 1), &source, &mut same_ws, None).is_ok());
    assert_eq!(same_ws, initial);

    let mut diff_ws = initial.clone();
    assert!(matches!(
        inherited_files(&binding("ws-gemini", 1), &source, &mut diff_ws, None),
        Err(Fault::Rule("FILE_ACCESS_REQUIRED", _))
    ));

    let mut diff_rev = initial.clone();
    assert!(matches!(
        inherited_files(&binding("ws-codex", 2), &source, &mut diff_rev, None),
        Err(Fault::Rule("FILE_ACCESS_REQUIRED", _))
    ));

    let mut empty = Scopes::default();
    assert!(inherited_files(&binding("ws-gemini", 1), &source, &mut empty, None).is_ok());
}

#[test]
fn inherited_files_accepts_matching_cross_workspace_proof_and_refuses_mismatches() {
    let source = source_attempt("ws-codex", 1);
    let target = binding("ws-gemini", 1);
    let initial = Scopes {
        files: vec![file_scope(
            STORAGE,
            "/approved/src/shared.rs",
            "/approved/src/shared.rs",
            Access::Write,
        )],
        lanes: Vec::new(),
    };

    let matching = verified_proof(
        "ws-gemini",
        vec![file_scope(
            STORAGE,
            "/approved/src/shared.rs",
            "/approved/alias/shared.rs",
            Access::Write,
        )],
    );
    let mut accepted = initial.clone();
    assert!(inherited_files(&target, &source, &mut accepted, Some(&matching)).is_ok());
    assert_eq!(accepted.files[0].declared_path, "/approved/alias/shared.rs");

    for bad_files in [
        vec![file_scope(
            STORAGE,
            "/approved/src/other.rs",
            "/approved/src/other.rs",
            Access::Write,
        )],
        vec![file_scope(
            STORAGE,
            "/approved/src/shared.rs",
            "/approved/src/shared.rs",
            Access::Read,
        )],
        vec![
            file_scope(
                STORAGE,
                "/approved/src/shared.rs",
                "/approved/src/shared.rs",
                Access::Write,
            ),
            file_scope(
                STORAGE,
                "/approved/src/extra.rs",
                "/approved/src/extra.rs",
                Access::Read,
            ),
        ],
    ] {
        let proof = verified_proof("ws-gemini", bad_files);
        let mut candidate = initial.clone();
        assert!(matches!(
            inherited_files(&target, &source, &mut candidate, Some(&proof)),
            Err(Fault::Rule("ROOT_MISMATCH", _))
        ));
    }
}

fn work_for(session: &str) -> Work<'static> {
    Work {
        project: "proj-1",
        task: "task-1",
        actor: crate::projects::Actor {
            principal: session.into(),
            issuer: session.into(),
            generation: 1,
            proof: None,
            key_version: 0,
            command_id: String::new(),
        },
        binding: None,
        generation: super::super::StoreGeneration {
            incarnation: uuid::Uuid::nil(),
            epoch: 1,
        },
        ticket: json!({}),
        assigned_owner: false,
        settings: json!({}),
        events: Vec::new(),
    }
}

#[test]
fn holders_filters_same_session_and_keeps_displaced() {
    let root = source_attempt("ws-codex", 1);
    let same_work = work_for("session-source");
    assert!(holders(&same_work, std::slice::from_ref(&root)).is_empty());

    let mut child = source_attempt("ws-codex", 1);
    child.id = "att-child".into();
    child.session = Some("session-child".into());
    child.parent = Some(root.id.clone());
    let child_recipients = holders(&same_work, &[child, root.clone()]);
    assert_eq!(child_recipients.len(), 1);
    assert_eq!(child_recipients[0].session_id, "session-child");

    let displaced = holders(&work_for("session-target"), std::slice::from_ref(&root));
    assert_eq!(displaced.len(), 1);
    assert_eq!(displaced[0].session_id, "session-source");
}

#[test]
fn takeover_bodies_split_stop_work_from_observer_wording() {
    let (body, observer, recovery) =
        takeover::bodies(("Worker", "implementation", "context loss"), true, false);
    assert!(recovery && observer.is_none());
    assert!(body.contains("recovered its own implementation claim"));
    assert!(!body.contains("Your claim ended") && !body.contains("Stop changing its files"));

    let (body, obs, recovery) =
        takeover::bodies(("Worker", "implementation", "recover root"), true, true);
    assert!(!recovery && body.contains("Your claim ended. Stop changing its files"));
    let obs = obs.expect("child-displacement observer body");
    assert!(obs.contains("displaced child holders were notified separately"));
    assert!(!obs.contains("Your claim ended") && !obs.contains("Stop changing its files"));

    let (body, obs, recovery) =
        takeover::bodies(("Worker", "implementation", "reassigned"), false, true);
    assert!(!recovery && body.contains("Your claim ended. Stop changing its files"));
    let obs = obs.expect("cross-session observer body");
    assert!(obs.contains("reassigned to a new holder session"));
    assert!(!obs.contains("Your claim ended") && !obs.contains("Stop changing its files"));

    let (body, obs, recovery) = takeover::bodies(("Worker", "review", "owner claim"), false, false);
    assert!(!recovery && obs.is_none());
    assert!(!body.contains("Your claim ended") && !body.contains("Stop changing its files"));
}
