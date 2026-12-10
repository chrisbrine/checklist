use super::*;
use checklist_domain::{
    authority::{
        FILE_SCOPE_PROOF_META, FileScope, FileScopeReport, RequestedFile, SignedFileScopes,
    },
    identity::{Signature, encode_secret},
};
use std::{io, sync::Arc, time::Duration};
use upload_retry::{PROOF, fake_server};

#[tokio::test]
async fn file_scope_batch_uses_claim_admission_and_preserves_member_order() {
    let command = Uuid::new_v4();
    let (session, requests) = fake_server(vec![
        ("200 OK", json!({"jsonrpc":"2.0","id":"checklist-catalog","result":{"tools":[
            {"name":"batch_claim","annotations":{"readOnlyHint":false},"inputSchema":{"properties":{}}}
        ]}})),
        ("200 OK", admission(command)),
        ("200 OK", json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{
            "command_id":command,"command_outcome":"succeeded"}}})),
    ]).await;
    let mut mcp = Mcp::new(session);
    let source: Arc<dyn channel::SourceCapture> = Arc::new(ScopeSigner);
    let mut verify = async |_| Ok(None);
    let mut binding = channel::LiveBinding::new(Some(&source), &mut verify);
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"batch_claim",
        "arguments":{"project_id":"project","batch_id":"batch","expected_revision":1,"policy_revision":2}}});
    let reply = mcp
        .exchange_with_dispatch(
            request,
            Some(Instant::now() + Duration::from_secs(5)),
            async |id| {
                assert_eq!(id, Some(command));
                Ok(())
            },
            &mut binding,
        )
        .await;
    assert_eq!(
        reply["result"]["structuredContent"]["command_outcome"],
        "succeeded"
    );
    let requests = requests.await.unwrap();
    assert_eq!(requests[1].path, "/v1/command-admissions");
    assert_eq!(
        requests[1].body["batch_claim"],
        json!({"project_id":"project","batch_id":"batch"})
    );
    let params = &requests[2].body["params"];
    assert_eq!(params["name"], "batch_claim");
    let files = &params["_meta"][FILE_SCOPE_PROOF_META]["report"]["files"];
    assert_eq!(files[0]["declared_path"], "/root/one");
    assert_eq!(files[1]["declared_path"], "/root/two");
}

fn admission(command: Uuid) -> Value {
    json!({"command_id":command,"command_admission":PROOF,
        "file_scope_binding":{"session_id":"session","session_generation":1,"workspace_id":"workspace",
            "workspace_revision":1,"root_fingerprint":Digest::hash(b"root")},
        "frozen_file_scopes":[{"path":"/root/one","access":"write"},{"path":"/root/two","access":"read"}]})
}

struct ScopeSigner;

impl channel::SourceCapture for ScopeSigner {
    fn prove_file_scopes(
        &self,
        command: channel::FileScopeCommand<'_>,
        files: &[RequestedFile],
    ) -> io::Result<SignedFileScopes> {
        assert_eq!(command.method, "batch_claim");
        let storage = "fleet-ext4-0000000000000001".to_owned();
        Ok(SignedFileScopes {
            report: FileScopeReport {
                binding: command.binding.clone(),
                root: "/root".into(),
                files: files
                    .iter()
                    .map(|file| FileScope {
                        storage_id: storage.clone(),
                        canonical_path: file.path.clone(),
                        declared_path: file.path.clone(),
                        access: file.access,
                    })
                    .collect(),
                storage,
            },
            expires_at: "2026-12-10T18:00:00Z".into(),
            signature: Signature::parse(&encode_secret(&[1; 64])).unwrap(),
        })
    }
}
