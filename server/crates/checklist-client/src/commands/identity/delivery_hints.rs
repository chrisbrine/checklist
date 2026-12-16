use super::{Machine, with_json};
use crate::commands::{Error, events::Sse, read_reply, safe_segment, send};
use reqwest::Method;
use serde_json::Value;

const PATH: &[&str] = &["v1", "host", "deliveries", "hints"];

impl Machine {
    pub async fn inactive_delivery_hint(&self, hint: &Value) -> Result<(), Error> {
        let response = send(with_json(self.post(PATH)?, hint)?).await?;
        match response.status() {
            reqwest::StatusCode::NO_CONTENT => Ok(()),
            status => Err(Error::Http(status)),
        }
    }

    pub async fn delivery_hint_stream(&self, checkpoint: Option<&str>) -> Result<Sse, Error> {
        let mut request = self
            .report_host(self.machine_access(self.server.request(Method::GET, PATH))?)
            .header("accept", "text/event-stream");
        if let Some(checkpoint) = checkpoint {
            request = request.header("last-event-id", checkpoint);
        }
        let response = send(request).await?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status()));
        }
        Sse::new(response, 1024)
    }

    pub async fn observations(&self, body: Value) -> Result<Value, Error> {
        self.host_post(&["v1", "host", "observations"], &body).await
    }

    pub async fn lease(&self, body: Value) -> Result<Value, Error> {
        self.host_post(&["v1", "host", "deliveries", "lease"], &body)
            .await
    }

    pub async fn delivery_result(&self, delivery_id: &str, body: Value) -> Result<Value, Error> {
        safe_segment(delivery_id)?;
        self.host_post(&["v1", "host", "deliveries", delivery_id, "result"], &body)
            .await
    }

    async fn host_post(&self, route: &[&str], body: &Value) -> Result<Value, Error> {
        if !body.is_object() {
            return Err(Error::Invalid("expected machine route arguments"));
        }
        read_reply(with_json(self.post(route)?, body)?).await
    }
}
