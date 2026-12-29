use super::*;

pub(super) struct Browser<'a>(pub(super) &'a Http, pub(super) &'a Reader);

impl Browser<'_> {
    pub(super) fn read(&self, path: &str) -> RequestBuilder {
        self.0
            .browser_request(&self.0.gateway, Method::GET, path, self.1)
    }

    pub(super) fn post(&self, path: &str, data: Value) -> RequestBuilder {
        json_post(
            self.0
                .browser_request(&self.0.gateway, Method::POST, path, self.1),
            data,
        )
    }

    pub(super) fn challenge(
        &self,
        action: BrowserAction,
        args: &Value,
        id: Option<&str>,
    ) -> RequestBuilder {
        self.challenge_method(action.method(), Some(PROJECT), args, id)
    }

    pub(super) fn challenge_method(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        id: Option<&str>,
    ) -> RequestBuilder {
        let mut input = json!({"method": method, "args": args});
        if let Some(project) = project {
            input["project_id"] = json!(project);
        }
        if let Some(id) = id {
            input["command_id"] = json!(id);
        }
        self.post(CHALLENGE_PATH, input)
    }

    pub(super) fn command(&self, action: BrowserAction, args: &Value) -> RequestBuilder {
        self.post(
            &format!("/v1/commands/{}", action.method()),
            json!({"project_id":PROJECT,"args":args}),
        )
    }

    pub(super) fn command_with(
        &self,
        action: BrowserAction,
        args: &Value,
        challenge: &Value,
    ) -> RequestBuilder {
        self.post(
            &format!("/v1/commands/{}", action.method()),
            command_args(args, challenge),
        )
    }

    pub(super) fn signed(&self, request: RequestBuilder, challenge: &Value) -> RequestBuilder {
        let signature = self
            .1
            .key
            .sign_bytes(&serde_jcs::to_vec(&challenge["envelope"]).unwrap());
        request
            .header(
                "checklist-challenge-id",
                challenge["challenge_id"].as_str().unwrap(),
            )
            .header(
                "checklist-command-admission",
                challenge["command_admission"].as_str().unwrap(),
            )
            .header("checklist-signature", signature)
    }

    pub(super) async fn submit(&self, action: BrowserAction, args: &Value) -> Value {
        let challenge = body(self.challenge(action, args, None)).await;
        let receipt =
            body(self.signed(self.command_with(action, args, &challenge), &challenge)).await;
        assert_eq!(receipt["proof_kind"], "browser_authelia_session");
        assert_eq!(receipt["status"], "succeeded");
        assert_eq!(receipt["result"]["project_id"], PROJECT);
        receipt
    }

    pub(super) async fn submit_owner(
        &self,
        path: &str,
        method: &str,
        project: Option<&str>,
        args: &Value,
    ) -> Value {
        let challenge = body(self.challenge_method(method, project, args, None)).await;
        let mut payload = json!({"args": args, "command_id": challenge["command_id"]});
        if let Some(project) = project {
            payload["project_id"] = json!(project);
        }
        let receipt = body(self.signed(self.post(path, payload), &challenge)).await;
        assert_eq!(receipt["proof_kind"], "browser_authelia_session");
        assert_eq!(receipt["status"], "succeeded");
        receipt
    }

    pub(super) async fn actions(&self, expected: &[&str]) {
        for path in ["/v1/projects", "/v1/workspace/bootstrap"] {
            let reply = body(self.read(path)).await;
            assert_eq!(
                reply["data"]["projects"][0]["writable_actions"],
                json!(expected)
            );
        }
    }
}
