pub use checklist_difftest_support::assembly as assembly;
#[path = "catalog/attachment_fixture.rs"]
mod attachment_fixture;
#[path = "catalog/disabled_contact.rs"]
mod disabled_contact;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "catalog/owner_proof.rs"]
mod owner_proof;
#[path = "catalog/projects.rs"]
mod projects;
#[path = "catalog/roles.rs"]
mod roles;
#[path = "catalog/scoped_communication.rs"]
mod scoped_communication;
#[path = "catalog/scoped_storage.rs"]
mod scoped_storage;
#[path = "catalog/support.rs"]
mod support;
#[path = "catalog/work.rs"]
mod work;
mod parity {
    #[path = "../catalog/broker_assets.rs"]
    mod broker_assets;
    #[path = "../catalog/icon_upload.rs"]
    mod icon_upload;
    mod tickets;
    mod upload;
}

use assembly::{Assembly, binding, json_response};
use attachment_fixture::evidence_caller;
use checklist_store_identity::Credentials;
use identity_fixture::{OTHER_PROJECT, PROJECT};
use reqwest::StatusCode;
use serde_json::{Value, json};
use support::{
    assert_assembled_refusal, catalog_ticket, catalog_tool, direct_catalog, metadata_tool, modern,
};
