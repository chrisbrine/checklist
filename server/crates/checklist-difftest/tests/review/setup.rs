//! Review fixtures with real provider grants and separate enrolled conversations.
use crate::{
    identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding},
    scenarios::Case,
};
use checklist_domain::identity::{KeyPurpose, Permission};

fn review_fixture_methods() -> impl Iterator<Item = &'static &'static str> + Clone {
    checklist_api::review::WORKER_COMMANDS
        .iter()
        .chain(checklist_api::review::REVIEWER_COMMANDS)
        .chain(&[
            "work_claim",
            "work_release",
            "session_inbox",
            "task_context",
        ])
        .chain(&["work_checkpoint"])
}

#[test]
fn review_fixture_enrolls_the_inbox_capability() {
    let mut methods = review_fixture_methods().copied();
    assert!(methods.clone().any(|method| method == "work_claim"));
    assert!(methods.any(|method| method == "session_inbox"));
}

impl Case {
    pub(super) async fn new() -> Self {
        Self::with_providers(["codex"; 5]).await
    }

    pub(super) async fn with_providers(providers: [&str; 5]) -> Self {
        // Each fixture runs all migrations. Bound concurrent migration locks in the gate's PostgreSQL.
        static MIGRATIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let fixture = {
            let _migration = MIGRATIONS.lock().await;
            Fixture::new().await
        };
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        approval.providers.extend(providers.map(str::to_owned));
        let methods = review_fixture_methods();
        approval.workspaces[0]
            .capabilities
            .extend(methods.clone().map(|m| (*m).to_owned()));
        let target = key.target("review-machine", KeyPurpose::MachineAttestation);
        let machine = fixture.enroll_machine_target(&key, target, approval).await;
        let mut agents = Vec::new();
        for (n, provider) in providers.into_iter().enumerate() {
            let mut binding = native_binding();
            binding.provider = provider.into();
            binding.roles.insert("reviewer".into());
            binding
                .capabilities
                .extend(methods.clone().map(|m| (*m).to_owned()));
            binding.conversation = format!("review-conversation-{n}");
            binding.native_installation = format!("review-installation-{n}");
            agents.push(fixture.agent(&key, &machine, &binding).await);
        }
        let mut db = fixture.pool.begin().await.unwrap();
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
            .bind(PROJECT)
            .execute(&mut *db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Fixture')")
            .bind(PROJECT).execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)")
            .bind(PROJECT).execute(&mut *db).await.unwrap();
        sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
            .bind(PROJECT)
            .execute(&mut *db)
            .await
            .unwrap();
        db.commit().await.unwrap();
        fixture.store.prepare_event_window().await.unwrap();
        Self { fixture, agents }
    }
}
