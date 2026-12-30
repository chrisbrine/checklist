//! Project seeding and agent enrollment helpers for CL-806 live regressions.

use crate::suite_pass40_cl806::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding,
};
use checklist_api_registry::registry::catalog_capabilities;
use checklist_domain::identity::{KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) const EPIC_ID: &str = "cl806-epic";

pub(crate) struct SubmittedTarget {
    pub(crate) task_id: String,
    pub(crate) manifest_id: String,
    pub(crate) request_id: String,
    pub(crate) artifact_id: String,
    pub(crate) artifact_sha: String,
}

impl SubmittedTarget {
    pub(crate) fn context_args(&self) -> Value {
        json!({
            "project_id": PROJECT,
            "task_id": self.task_id,
            "review_request_id": self.request_id,
            "target_manifest_id": self.manifest_id,
            "gate": "review",
        })
    }
}

pub(crate) struct ReviewClaim {
    pub(crate) attempt_id: String,
    pub(crate) claim_token: String,
    pub(crate) post_ctx: Value,
}

pub(crate) async fn seed_project(fixture: &Fixture) {
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&mut *db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,'CL806-E1',1,'CL-806')",
    )
    .bind(PROJECT)
    .bind(EPIC_ID)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) \
         SELECT $1,name,1,name,name,position \
         FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.projects SET agent_rule_changes='allowed', \
         details = jsonb_set(COALESCE(details,'{}'::jsonb), '{policy}', \
           COALESCE(details->'policy','{}'::jsonb) || \
           '{\"allowed_providers\":[\"codex\",\"claude\",\"gemini\"],\"roles\":{\"reviewer\":{\"providers\":[\"codex\",\"claude\",\"gemini\"]}}}'::jsonb, true) \
         WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.projects \
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,\
          settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number) \
         VALUES($1,1,'Other Project','OTH','allowed',1,1,1,1,30,1,1,1) ON CONFLICT DO NOTHING",
    )
    .bind(OTHER_PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
    fixture.store.prepare_event_window().await.unwrap();
}

pub(crate) async fn enroll_agents(fixture: &Fixture) -> (Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.providers.insert("codex".into());
    let mut all_caps: BTreeSet<String> = BTreeSet::new();
    for role in ["worker", "reviewer"] {
        all_caps.extend(catalog_capabilities(role).into_iter().map(str::to_owned));
    }
    approval.workspaces[0].capabilities = all_caps;
    let target = key.target("cl806-machine", KeyPurpose::MachineAttestation);
    let machine = fixture.enroll_machine_target(&key, target, approval).await;

    let mut impl_bind = native_binding();
    impl_bind.provider = "codex".into();
    impl_bind.conversation = "cl806-impl-conv".into();
    impl_bind.native_installation = "cl806-impl-inst".into();
    impl_bind.roles = BTreeSet::from(["worker".to_owned()]);
    impl_bind.capabilities = catalog_capabilities("worker")
        .into_iter()
        .map(str::to_owned)
        .collect();
    let implementer = fixture.agent(&key, &machine, &impl_bind).await;

    let mut rev_bind = native_binding();
    rev_bind.provider = "codex".into();
    rev_bind.conversation = "cl806-rev-conv".into();
    rev_bind.native_installation = "cl806-rev-inst".into();
    rev_bind.roles = BTreeSet::from(["reviewer".to_owned()]);
    rev_bind.capabilities = catalog_capabilities("reviewer")
        .into_iter()
        .map(str::to_owned)
        .collect();
    let reviewer = fixture.agent(&key, &machine, &rev_bind).await;

    let mut reader_bind = native_binding();
    reader_bind.provider = "codex".into();
    reader_bind.conversation = "cl806-reader-conv".into();
    reader_bind.native_installation = "cl806-reader-inst".into();
    reader_bind.roles = BTreeSet::from(["reviewer".to_owned()]);
    reader_bind.capabilities = BTreeSet::from([
        "attachment_read".to_owned(),
        "attachment_read_release".to_owned(),
    ]);
    let attachment_reader = fixture.agent(&key, &machine, &reader_bind).await;

    (implementer, reviewer, attachment_reader)
}
