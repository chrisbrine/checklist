use super::*;

#[path = "epic_move.rs"]
mod epic_move;

#[path = "epic_delete_keys.rs"]
mod epic_delete_keys;

#[path = "epic_delete_history.rs"]
mod epic_delete_history;

impl Server {
    pub(super) async fn task(&self, title: &str, epic: &Value) -> Value {
        self.owner(
            "task_create",
            json!({"title":title,"brief":"Synthetic","epic_id":id(epic)}),
        )
        .await
    }

    pub(super) async fn task_now(&self, task: &Value) -> Value {
        data(
            send(
                self.client
                    .get(format!(
                        "{}/v1/projects/{}/tickets/{}",
                        self.projects,
                        self.project,
                        id(task)
                    ))
                    .bearer_auth(&self.fixture.owner.access_token),
            )
            .await,
        )
    }

    pub(super) async fn grouped_task(
        &self,
        group: &Value,
        title: &str,
        epic: &Value,
    ) -> (Value, Value) {
        let task = self.task(title, epic).await;
        let group = data(self.change(group, &task, "add", None).await);
        (group, self.task_now(&task).await)
    }
}
