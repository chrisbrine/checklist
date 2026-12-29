#[path = "binding.rs"]
mod binding;
#[path = "ended.rs"]
mod ended;
#[path = "lasting.rs"]
mod lasting;
#[path = "refusals.rs"]
mod refusals;

use super::case::{Case, assert_project_ids, enroll};
use super::claim::claim;
use super::fixtures::{self, Key, PROJECT};
use checklist_api_identity::host_attestation;
use checklist_domain::identity::{BrokerBinding, Permission};
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::AgentEnroll;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
