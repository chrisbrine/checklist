use crate::identity_fixture::{Key, Signed, pair, service, sign_command_as};
use axum::{body::Body, http::Request};
use checklist_api_objects::object_routes::admit_commit;
use checklist_domain::identity::{Audience, KeyPurpose, encode_secret};
use checklist_object_operations::{
    uploads::{CommitOperation, commit_proof_digest},
    versions::Objects,
};
use checklist_store_admission::{OperationState, Receipt, ReceiptOutcome};
use checklist_store_core::Identity;
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::IdentityService;
use checklist_store_runtime::identity::fixture::credentials;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

pub(super) struct Owner {
    identity: Arc<IdentityService>,
    credentials: Credentials,
    key: Key,
}

impl Owner {
    pub(super) async fn new(pool: &PgPool, server_id: Uuid, incarnation: Uuid) -> Self {
        let (identity, operator) = service(
            pool,
            Identity {
                server_id,
                incarnation,
            },
        );
        let key = Key::new();
        let id = "fixture-4a-owner";
        let approval = credentials(&identity)
            .approve_first_owner(
                &operator,
                id,
                Key::new().public(),
                key.target(id, KeyPurpose::OwnerSigning),
            )
            .await
            .expect("approve synthetic owner");
        let credentials = pair(&identity, Audience::Owner, &approval, &key).await;
        Self {
            identity: Arc::new(identity),
            credentials,
            key,
        }
    }

    pub(super) fn id(&self) -> &str {
        &self.credentials.issuer_id
    }

    pub(super) fn access(&self) -> &str {
        &self.credentials.access_token
    }

    pub(super) fn identity(&self) -> Arc<IdentityService> {
        self.identity.clone()
    }

    pub(super) async fn sign_commit<'a>(
        &'a self,
        project: &'a str,
        upload: Uuid,
    ) -> SignedCommit<'a> {
        let signed = sign_command_as(
            &self.identity,
            &self.credentials,
            &self.key,
            "upload_commit",
            Some(project),
            &json!({ "upload_id": upload }),
        )
        .await;
        SignedCommit {
            owner: self,
            project,
            upload,
            signed,
        }
    }
}

pub(super) struct SignedCommit<'a> {
    owner: &'a Owner,
    project: &'a str,
    upload: Uuid,
    signed: Signed,
}

impl SignedCommit<'_> {
    pub(super) fn proof_digest(&self) -> String {
        commit_proof_digest(self.signed.mutation().admission.unwrap()).unwrap()
    }

    pub(super) async fn submit(&self, objects: &Arc<Objects>) -> Receipt {
        let mutation = self.signed.mutation();
        let signature = &self.signed.headers;
        let request = Request::post(format!(
            "/v1/projects/{}/uploads/{}/commit",
            self.project, self.upload
        ))
        .header(
            "authorization",
            format!("Bearer {}", self.owner.credentials.access_token),
        )
        .header("content-type", "application/json")
        .header("checklist-command-id", mutation.command_id)
        .header("checklist-command-admission", mutation.admission.unwrap())
        .header("checklist-device-id", &signature.device_id)
        .header("checklist-challenge-id", signature.challenge_id.to_string())
        .header(
            "checklist-signature",
            encode_secret(signature.signature.as_bytes()),
        )
        .body(Body::from("{}"))
        .unwrap();
        let (parts, body) = request.into_parts();
        admit_commit(
            &self.owner.identity,
            objects,
            self.project.to_owned(),
            self.upload,
            &parts,
            body,
        )
        .await
        .map_err(|failure| failure.code)
        .expect("4A commit admission")
        .receipt
    }

    pub(super) async fn admit(&self, objects: &Arc<Objects>) -> CommitOperation {
        let receipt = self.submit(objects).await;
        let command = self.signed.mutation().command_id;
        assert_eq!(receipt.command_id, command);
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
            panic!(
                "upload admission must queue before claiming or copying: {:?}",
                receipt.outcome
            );
        };
        assert_eq!(operation.state, OperationState::Queued);
        CommitOperation {
            id: operation.id,
            command: command.parse().unwrap(),
            upload: self.upload,
        }
    }

    pub(super) async fn receipt(&self) -> Receipt {
        self.owner
            .identity
            .owner_receipt(
                &self.owner.credentials.access_token,
                Some(self.project),
                self.signed.mutation().command_id,
            )
            .await
            .expect("read the canonical 4A receipt")
    }

    pub(super) async fn assert_state(&self, operation: CommitOperation, state: OperationState) {
        let receipt = self.receipt().await;
        assert_eq!(receipt.command_id, operation.command.to_string());
        let ReceiptOutcome::Operation(operation_receipt) = &receipt.outcome else {
            panic!("expected the original operation receipt: {receipt:?}");
        };
        assert_eq!(operation_receipt.id, operation.id);
        assert_eq!(operation_receipt.state, state);
    }
}
