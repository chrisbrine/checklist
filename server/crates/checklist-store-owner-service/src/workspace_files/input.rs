use super::{BIND, REVEAL, SAVE};
use checklist_domain::identity::{Digest, Signature, identifier_valid};
use checklist_store_core::Error;
use checklist_store_projects::{
    Fault,
    keys::{check_ident, raw_str},
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Bind {
    pub expected_revision: i64,
    pub root: Root,
    pub machine_proof: Proof,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Root {
    pub root_ref: Uuid,
    pub device: String,
    pub inode: String,
    pub root_fingerprint: Digest,
    pub label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    pub machine_id: String,
    pub machine_generation: i64,
    pub machine_grant_generation: i64,
    pub expires_at: i64,
    pub signature: Signature,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Save {
    pub task_id: String,
    pub expected_ticket_revision: i64,
    pub workspace_revision: i64,
    pub attachment_id: Option<String>,
    pub expected_revision: Option<i64>,
    pub file: File,
    pub request: Option<Request>,
    pub machine_proof: Proof,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct File {
    pub local_ref: Uuid,
    pub kind: Kind,
    pub name: String,
    pub size: i64,
    pub sha256: Digest,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    File,
    Directory,
}

impl Kind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub request_id: String,
    pub expected_revision: i64,
    pub form_revision: i64,
    pub file_request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reveal {
    pub task_id: String,
    pub execution_id: String,
    pub expected_revision: i64,
    pub workspace_revision: i64,
    pub local_ref: Uuid,
    pub sha256: Digest,
    pub machine_proof: Proof,
}

pub(super) enum Input {
    Bind(Bind),
    Save(Save),
    Reveal(Reveal),
}

impl Input {
    pub(super) fn parse(method: &str, args: &Value) -> Result<Self, Fault> {
        check_task_id(method, args)?;
        let parsed = match method {
            BIND => Self::Bind(parse(args)?),
            SAVE => Self::Save(parse(args)?),
            REVEAL => Self::Reveal(parse(args)?),
            _ => return Err(Error::NotFound.into()),
        };
        if !parsed.valid()? {
            return Err(Error::InvalidInput.into());
        }
        Ok(parsed)
    }

    fn valid(&self) -> Result<bool, Error> {
        let operation_valid = match self {
            Self::Bind(input) => positive(input.expected_revision) && input.root.valid()?,
            Self::Save(input) => input.valid(),
            Self::Reveal(input) => input.valid(),
        };
        Ok(operation_valid && self.proof().valid())
    }

    pub(super) fn proof(&self) -> &Proof {
        match self {
            Self::Bind(input) => &input.machine_proof,
            Self::Save(input) => &input.machine_proof,
            Self::Reveal(input) => &input.machine_proof,
        }
    }
}

impl Root {
    fn valid(&self) -> Result<bool, Error> {
        Ok(!self.root_ref.is_nil()
            && label(&self.label)
            && canonical_u64(&self.device, 0)
            && canonical_u64(&self.inode, 1)
            && Digest::canonical(&(
                "checklist-cli-workspace-v1",
                self.root_ref,
                &self.device,
                &self.inode,
            ))? == self.root_fingerprint)
    }
}

impl Proof {
    fn valid(&self) -> bool {
        identifier_valid(&self.machine_id)
            && positive(self.machine_generation)
            && positive(self.machine_grant_generation)
            && positive(self.expires_at)
    }
}

impl Save {
    fn valid(&self) -> bool {
        let attachment_ok = match (&self.attachment_id, self.expected_revision) {
            (None, None) => true,
            (Some(id), Some(revision)) => identifier_valid(id) && positive(revision),
            _ => false,
        };
        positive(self.expected_ticket_revision)
            && positive(self.workspace_revision)
            && attachment_ok
            && !self.file.local_ref.is_nil()
            && label(&self.file.name)
            && (0..=9_007_199_254_740_991).contains(&self.file.size)
            && self
                .request
                .as_ref()
                .map_or(matches!(self.file.kind, Kind::File), Request::valid)
    }
}

impl Request {
    fn valid(&self) -> bool {
        identifier_valid(&self.request_id)
            && identifier_valid(&self.file_request_id)
            && positive(self.expected_revision)
            && positive(self.form_revision)
    }
}

impl Reveal {
    fn valid(&self) -> bool {
        identifier_valid(&self.execution_id)
            && positive(self.expected_revision)
            && positive(self.workspace_revision)
            && !self.local_ref.is_nil()
    }
}

fn check_task_id(method: &str, args: &Value) -> Result<(), Fault> {
    if matches!(method, SAVE | REVEAL)
        && let Some(raw) = args.get("task_id")
    {
        check_ident("task_id", raw_str("task_id", raw)?)?;
    }
    Ok(())
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, Error> {
    serde_json::from_value(value.clone()).map_err(|_| Error::InvalidInput)
}

fn positive(value: i64) -> bool {
    (1..=9_007_199_254_740_991).contains(&value)
}

fn label(value: &str) -> bool {
    !value.trim().is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 200
        && !value
            .chars()
            .any(|ch| matches!(ch, '/' | '\\') || ch.is_control())
}

fn canonical_u64(value: &str, min: u64) -> bool {
    value
        .parse::<u64>()
        .is_ok_and(|number| number >= min && number.to_string() == value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assert_malformed_task_id(method: &str) {
        for bad in [json!(""), json!("bad\nkey"), json!(123)] {
            let err = Input::parse(method, &json!({"task_id": bad}))
                .err()
                .expect("expected field error");
            assert!(
                matches!(&err, Fault::Rule("INVALID_INPUT", details) if details == &json!({"field": "task_id"})),
                "{method} {bad}: {err:?}"
            );
        }
    }

    #[test]
    fn malformed_task_id_reports_field_on_save_and_reveal() {
        assert_malformed_task_id(SAVE);
        assert_malformed_task_id(REVEAL);
    }
}
