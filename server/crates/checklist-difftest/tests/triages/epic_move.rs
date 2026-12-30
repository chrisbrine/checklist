//! The documented `group_membership` Epic move route: `kind=epic`, `action=move`.
use super::*;
use checklist_store_runtime::projects::Read;

impl Server {
    async fn epic_now(&self, epic: &Value) -> Value {
        let view = self
            .fixture
            .service
            .read_project_resource(
                &self.fixture.owner.access_token,
                Read::Epics(&self.project),
                &json!({}),
            )
            .await
            .unwrap();
        view.data["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["id"] == epic["id"])
            .cloned()
            .unwrap()
    }

    async fn epic_move(&self, args: Value) -> Value {
        self.project_response("group_membership", &args).await
    }
}

fn move_args(target: &Value, task: &Value, source: &Value) -> Value {
    json!({"kind":"epic","action":"move","group_id":target["id"],
        "expected_revision":target["revision"],"task_id":task["id"],
        "expected_task_revision":task["revision"],"from_epic_id":source["id"],
        "from_epic_revision":source["revision"]})
}

#[checklist_test_pg::pg_test]
async fn epic_move_applies_the_documented_guards() {
    let server = Server::start().await;
    let first = server.epic("Source Epic").await;
    let second = server.epic("Destination Epic").await;
    let task = server.task("Moving ticket", &first).await;
    let (source, target) = (server.epic_now(&first).await, server.epic_now(&second).await);

    let mut stale = move_args(&target, &task, &source);
    stale["from_epic_revision"] = json!(source["revision"].as_i64().unwrap() + 1);
    let refused = server.epic_move(stale).await;
    assert_eq!(code(&refused), "REVISION_CONFLICT", "{refused}");
    assert_eq!(refused["error"]["details"]["current_revision"], source["revision"]);

    let mut add = move_args(&target, &task, &source);
    add["action"] = json!("add");
    let unconfirmed = server.epic_move(add).await;
    assert_eq!(code(&unconfirmed), "EPIC_MOVE_REQUIRED", "{unconfirmed}");
    assert_eq!(unconfirmed["error"]["details"]["from_epic_id"], source["id"]);
    let unchanged = server.task_now(&task).await;
    assert_eq!(unchanged["epic_id"], first["id"]);
    assert_eq!(unchanged["revision"], task["revision"]);
    assert_eq!(server.epic_now(&first).await["revision"], source["revision"]);
    assert_eq!(server.epic_now(&second).await["revision"], target["revision"]);

    let moved = data(server.epic_move(move_args(&target, &task, &source)).await);
    assert_eq!(moved["id"], second["id"]);
    let after = server.task_now(&task).await;
    assert_eq!(after["epic_id"], second["id"]);
    assert_eq!(after["revision"], task["revision"].as_i64().unwrap() + 1);
    assert_ne!(server.epic_now(&first).await["revision"], source["revision"]);
}
