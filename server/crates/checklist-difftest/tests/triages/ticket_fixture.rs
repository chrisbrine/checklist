use super::*;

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
        let added = data(self.change(group, &task, "add", None).await);
        assert_eq!(added["task_revisions"][0]["task_id"], task["id"]);
        (self.list(&added).await, self.task_now(&task).await)
    }
}
