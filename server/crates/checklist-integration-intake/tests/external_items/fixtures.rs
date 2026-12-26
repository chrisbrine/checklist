//! Fake provider manifest, config, and item wrappers for `CL-755` tests.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ExternalItem, FakeItemRecord, FakeSourceConfig, IntegrationProviderManifest,
};
use time::OffsetDateTime;

use crate::common::{fake_manifest, make_github_item, valid_fake_config};

pub(crate) fn github_manifest() -> IntegrationProviderManifest {
    fake_manifest(
        "github",
        "GitHub",
        "GitHub issues",
        "github.com",
        &["github.com", "api.github.com"],
    )
}

pub(crate) fn fake_config(
    secret: &str,
    scope: &str,
    items: Vec<FakeItemRecord>,
) -> FakeSourceConfig {
    valid_fake_config(secret, "github.com", scope, items, BTreeMap::new())
}

pub(crate) fn github_item(
    scope: &str,
    id: &str,
    title: &str,
    body: &str,
    ts: OffsetDateTime,
) -> ExternalItem {
    make_github_item(scope, id, title, body, ts)
}
