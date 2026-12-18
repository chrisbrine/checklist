use super::Failure;
use checklist_domain::identity::{Digest, identifier_valid};
use checklist_object_operations::versions::{Error, Issuer, Objects};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Add {
    pub(super) staged_upload: Uuid,
    pub(super) task_id: String,
    name: String,
    expected_sha256: Digest,
    expected_revision: Option<i64>,
    description: Option<String>,
}

impl Add {
    pub(super) fn parse(mut value: Value) -> Result<Self, Failure> {
        if value
            .as_object_mut()
            .and_then(|args| args.remove("mode"))
            .is_some_and(|mode| mode != "managed")
        {
            return Err(Failure::invalid());
        }
        let request: Self = serde_json::from_value(value).map_err(|_| Failure::invalid())?;
        if !identifier_valid(&request.task_id) {
            return Err(Failure {
                details: json!({"field": "task_id"}),
                ..Failure::invalid()
            });
        }
        if request.staged_upload.is_nil()
            || request.name.is_empty()
            || request.name.len() > 255
            || request
                .expected_revision
                .is_some_and(|revision| revision < 0)
            || request
                .description
                .as_ref()
                .is_some_and(|value| value.len() > 4000)
        {
            return Err(Failure::invalid());
        }
        Ok(request)
    }

    pub(super) async fn check(
        &self,
        objects: &Objects,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        command: Uuid,
    ) -> Result<(), Error> {
        objects
            .claim_attachment_commit(
                db,
                project,
                issuer,
                (self.staged_upload, command),
                (
                    &self.task_id,
                    &self.name,
                    self.expected_sha256.as_bytes(),
                    self.expected_revision,
                ),
            )
            .await
    }

    pub(super) fn placeholder(task_id: String) -> Self {
        Self {
            staged_upload: Uuid::nil(),
            task_id,
            name: String::new(),
            expected_sha256: Digest::hash(b""),
            expected_revision: None,
            description: None,
        }
    }

    pub(super) fn intent(&self, proof_digest: String) -> Value {
        json!({ "upload_id": self.staged_upload, "proof_digest": proof_digest,
                "description": self.description })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_add_requires_staged_scope_and_digest() {
        let args = json!({"staged_upload":"9e3643b0-7a34-4f4a-832c-210f6f070e4d",
            "task_id":"ticket","name":"artifact.txt","expected_sha256":"a".repeat(64)});
        assert!(Add::parse(args.clone()).is_ok());
        for key in ["staged_upload", "task_id", "name", "expected_sha256"] {
            let mut args = args.clone();
            args.as_object_mut().unwrap().remove(key);
            assert!(Add::parse(args).is_err(), "{key}");
        }
        let mut bad_task = args.clone();
        bad_task["task_id"] = json!("bad\nkey");
        let failure = Add::parse(bad_task).err().unwrap();
        assert_eq!(failure.code, "INVALID_INPUT");
        assert_eq!(failure.details, json!({"field": "task_id"}));
        let mut local_path = args;
        local_path["path"] = json!("/local/file");
        assert!(Add::parse(local_path).is_err());
    }
}
