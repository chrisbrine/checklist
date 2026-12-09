use super::transfer_and_recovery::seed_review_targets;
use super::*;

const ARGS: &str = r#"{"task_id":"review-item","expected_revision":1,"phase":"review",
    "gate":"review","target_manifest_id":"target","review_request_id":"request"}"#;

/// Review independence follows the native conversation, not the issuer app label
/// that every conversation of one app on one host shares.
pub(crate) async fn independence() {
    let c = Case::shared_installation().await;
    c.ticket(PROJECT, "review-item", false, false).await;
    c.ticket(PROJECT, "wrong", false, false).await;
    seed_review_targets(&c).await;
    imported_session(&c, "imported-generation", "authority-conversation-0").await;
    let principal = principal(&c, 0).await;
    let refused = [
        (
            0,
            json!({"session_id":c.session(0),"installation":"authority-installation"}),
        ),
        (0, json!({"principal":principal})),
        (0, json!({"session_id":"imported-generation"})),
        (
            0,
            json!({"installation":"auto-claude-0123/authority-conversation-0"}),
        ),
        (
            2,
            json!({"session_id":c.session(2),"parent_attempt_id":"parent"}),
        ),
    ];
    for (agent, recorded) in refused {
        contributors(&c, &recorded).await;
        let code = denied(c.command(agent, PROJECT, "work_claim", args(), None).await);
        assert_eq!(code, "REVIEW_INDEPENDENCE", "{recorded}");
    }
    contributors(
        &c,
        &json!({"session_id":c.session(1),"installation":"authority-installation"}),
    )
    .await;
    let review = c.command(0, PROJECT, "work_claim", args(), None).await;
    assert_eq!(review.unwrap()["task"]["status_category"], "review");
}

fn args() -> Value {
    serde_json::from_str(ARGS).unwrap()
}

async fn principal(c: &Case, agent: usize) -> String {
    sqlx::query_scalar("SELECT principal::text FROM checklist.sessions WHERE id=$1")
        .bind(c.session(agent))
        .fetch_one(&c.fixture.pool)
        .await
        .unwrap()
}

/// An earlier session generation of one conversation, as the importer records it.
async fn imported_session(c: &Case, session: &str, conversation: &str) {
    sqlx::query(
        "INSERT INTO checklist.sessions(id,revision,provider,native_installation,
         native_conversation_id,authorization_generation,state,details)
         VALUES($1,1,'claude','auto-claude-0123/legacy',$2,1,'fenced','{}')",
    )
    .bind(session)
    .bind(conversation)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
}

async fn contributors(c: &Case, recorded: &Value) {
    let mut db = c.fixture.pool.begin().await.unwrap();
    sqlx::query(
        "DELETE FROM checklist.manifest_contributors WHERE project_id=$1 AND manifest_id='target'",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifest_contributors(project_id,manifest_id,ordinal,principal,session_id,snapshot)
         VALUES($1,'target',0,$2,$3,$4)",
    )
    .bind(PROJECT)
    .bind(recorded["principal"].as_str())
    .bind(recorded["session_id"].as_str())
    .bind(recorded)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
}
