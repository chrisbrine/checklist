//! The trusted owner route: each command is signed by the enrolled owner device key over a
//! fresh owner challenge and sent to `POST /v1/commands/{method}` (CL-663). No agent route
//! can produce an owner answer, and nothing here writes an answer into the store directly.

use crate::suite_pass36_worker_resume::agent::Agent;
use crate::suite_pass36_worker_resume::board::Board;
use crate::suite_pass36_worker_resume::identity_fixture::{PROJECT, sign_command};
use checklist_domain::identity::encode_secret;
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

impl Board {
    /// One owner command on the signed route. Returns the reply `data`.
    pub(crate) async fn owner_command(&self, method: &str, args: Value) -> Value {
        self.trace.record(("owner device", "owner"), method, &args);
        let owner = &self.fixture.owner.access_token;
        let (status, reply) = self.signed_post(method, &args, owner).await;
        assert_eq!(status, StatusCode::OK, "owner {method}: {reply}");
        reply["data"].clone()
    }

    /// Sign `method` and its arguments with the owner device key, then post under `bearer`.
    async fn signed_post(&self, method: &str, args: &Value, bearer: &str) -> (StatusCode, Value) {
        let signed = sign_command(&self.fixture, method, Some(PROJECT), args).await;
        let mutation = signed.mutation();
        let proof = &signed.headers;
        let headers = vec![
            ("checklist-command-id", mutation.command_id.to_owned()),
            (
                "checklist-command-admission",
                mutation.admission.unwrap().to_string(),
            ),
            ("checklist-device-id", proof.device_id.clone()),
            ("checklist-challenge-id", proof.challenge_id.to_string()),
            (
                "checklist-signature",
                encode_secret(proof.signature.as_bytes()),
            ),
        ];
        self.post_command(method, (bearer, headers), args).await
    }

    /// An agent session's command admission on the owner route, without any owner signature.
    async fn unsigned_post(&self, method: &str, args: &Value, caller: &Credentials) -> StatusCode {
        let admitted = self.client(caller).admit().await.unwrap();
        let headers = vec![
            ("checklist-command-id", admitted.command_id.to_string()),
            ("checklist-command-admission", admitted.proof().to_owned()),
        ];
        let bearer = caller.access_token.as_str();
        self.post_command(method, (bearer, headers), args).await.0
    }

    /// `POST /v1/commands/{method}` with the project scope added to the signed arguments.
    async fn post_command(
        &self,
        method: &str,
        (bearer, headers): (&str, Vec<(&'static str, String)>),
        args: &Value,
    ) -> (StatusCode, Value) {
        let mut body = args.clone();
        body["project_id"] = json!(PROJECT);
        let url = format!("{}/v1/commands/{method}", self.origin);
        let mut request = self.http.post(url).bearer_auth(bearer);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let request = request.header("content-type", "application/json");
        let reply = request.body(body.to_string()).send().await.unwrap();
        let status = reply.status();
        let bytes = reply.bytes().await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Every agent route to an owner answer fails closed and leaves the request unanswered.
    pub(crate) async fn assert_agent_cannot_answer(
        &self,
        (agent, caller): (&mut Agent, &Credentials),
        answer: &Value,
    ) {
        let mut through_mcp = answer.clone();
        through_mcp["project_id"] = json!(PROJECT);
        let refused = agent.refused("human_request_answer", through_mcp).await;
        assert_eq!(refused["code"], "TOOL_UNAVAILABLE", "{refused}");
        agent.decide(
            &format!(
                "refused: {}",
                refused["code"].as_str().unwrap_or("tool not offered")
            ),
            "An agent has no answer tool; wait for the owner",
        );
        let unsigned = self
            .unsigned_post("human_request_answer", answer, caller)
            .await;
        assert_eq!(
            unsigned,
            StatusCode::FORBIDDEN,
            "agent bearer without owner proof: {unsigned}"
        );
        let token = &caller.access_token;
        let (replayed, reply) = self
            .signed_post("human_request_answer", answer, token)
            .await;
        assert_eq!(
            replayed,
            StatusCode::FORBIDDEN,
            "owner proof under an agent bearer: {reply}"
        );
        let row = (agent.label(), "d unanswered");
        self.trace
            .record(row, "POST /v1/commands/human_request_answer", answer);
        self.trace.decide(
            &format!("HTTP {unsigned} unsigned; HTTP {replayed} with a borrowed owner proof"),
            "No agent credential can mint an owner answer",
        );
        assert_eq!(
            self.fixture.count_responses().await,
            0,
            "no response recorded"
        );
    }
}
