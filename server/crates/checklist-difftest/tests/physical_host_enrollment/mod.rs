use checklist_difftest_support::identity::{Fixture, Signed};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::encode_secret;
use serde_json::Value;
use std::time::Duration;
use tokio::{net::TcpListener, task::JoinHandle};

pub(super) const MACHINE_ENROLLMENT: &str = "POST /v1/auth/machines/enrollments";

pub(super) struct OwnerRoute {
    url: String,
    task: JoinHandle<()>,
    client: reqwest::Client,
}

impl OwnerRoute {
    pub(super) async fn serve(fixture: &Fixture) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/auth/machines/enrollments",
            listener.local_addr().unwrap()
        );
        let router =
            checklist_api_identity::identity::router(fixture.service.clone(), json_projection, |name| {
                matches!(name, "settings_read" | "settings_write")
            });
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self { url, task, client }
    }

    pub(super) async fn approve(
        &self,
        fixture: &Fixture,
        signed: &Signed,
        args: &Value,
    ) -> reqwest::Response {
        let mutation = signed.mutation();
        self.client
            .post(&self.url)
            .bearer_auth(&fixture.owner.access_token)
            .header("Checklist-Device-Id", &signed.headers.device_id)
            .header(
                "Checklist-Challenge-Id",
                signed.headers.challenge_id.to_string(),
            )
            .header(
                "Checklist-Signature",
                encode_secret(signed.headers.signature.as_bytes()),
            )
            .header("Checklist-Command-Id", mutation.command_id)
            .header("Checklist-Command-Admission", mutation.admission.unwrap())
            .body(args.to_string())
            .send()
            .await
            .unwrap()
    }
}

impl Drop for OwnerRoute {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn json_projection(_: &Extensions, value: &Value) -> Response {
    Json(value).into_response()
}
