//! Recorded Sentry API v0 fixtures for organizations, projects, issues, comments and attachments.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use checklist_integration_core::{
    CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext, ExternalScope,
    ExternalVisibility, ResolvedCredential,
};

pub(crate) const TOKEN_VALID: &str = "sntrys_valid_integration_token";
pub(crate) const TOKEN_REJECTED: &str = "sntrys_rejected_token";
pub(crate) const TOKEN_EXPIRED: &str = "sntrys_expired_token";
pub(crate) const TOKEN_MISSING_WRITE: &str = "sntrys_missing_event_write";

pub(crate) fn observed_time() -> OffsetDateTime {
    OffsetDateTime::parse("2026-12-26T18:00:00Z", &Rfc3339).expect("valid fixed timestamp")
}

pub(crate) fn base_ctx(host: &str) -> EdgeRequestContext {
    EdgeRequestContext {
        correlation_id: "test-corr-sentry".to_owned(),
        host: host.to_owned(),
        observed_at: observed_time(),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    }
}

pub(crate) fn valid_cred() -> ResolvedCredential {
    let mut cred = ResolvedCredential::new(
        CredentialKind::InternalIntegrationToken,
        TOKEN_VALID,
        "sentry.io",
    );
    cred.account_hint = Some("acme".to_owned());
    cred
}

pub(crate) fn primary_scope(host: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: "acme/sudoku-ios".to_owned(),
        display_name: "acme/Sudoku iOS".to_owned(),
        visibility: ExternalVisibility::Private,
        host: host.to_owned(),
        metadata: BTreeMap::new(),
    }
}

pub(crate) fn rate_limited_scope(host: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: "acme/rate-limited".to_owned(),
        display_name: "acme/Rate Limited".to_owned(),
        visibility: ExternalVisibility::Private,
        host: host.to_owned(),
        metadata: BTreeMap::new(),
    }
}

pub(crate) fn org_json(slug: &str, name: &str, region_url: &str) -> Value {
    json!({
        "id": "2",
        "slug": slug,
        "name": name,
        "links": {
            "organizationUrl": format!("https://{slug}.sentry.io"),
            "regionUrl": region_url
        }
    })
}

pub(crate) fn project_json(id: &str, slug: &str, name: &str, platform: &str) -> Value {
    json!({
        "id": id,
        "slug": slug,
        "name": name,
        "platform": platform
    })
}

pub(crate) fn issue_1001_json() -> Value {
    json!({
        "id": "1001",
        "shortId": "SUDOKU-1A",
        "title": "NullPointerException: Attempt to unwrap nil daily board payload",
        "culprit": "com.acme.sudoku.PuzzleLoader.loadDaily",
        "permalink": "https://us.sentry.io/organizations/acme/issues/1001/",
        "level": "fatal",
        "status": "unresolved",
        "substatus": "ongoing",
        "platform": "swift",
        "firstSeen": "2026-12-26T16:30:00Z",
        "lastSeen": "2026-12-26T17:10:00Z",
        "count": "184",
        "userCount": 42,
        "assignedTo": { "id": "7", "name": "Ada Lovelace", "email": "ada@example.com" },
        "metadata": {
            "type": "NullPointerException",
            "value": "Attempt to unwrap nil daily board payload"
        },
        "firstRelease": { "version": "com.acme.sudoku@2.4.0+112" },
        "lastRelease": { "version": "com.acme.sudoku@2.4.1+113" },
        "tags": [
            { "key": "environment", "topValues": [{ "value": "production" }] },
            { "key": "os.name", "topValues": [{ "value": "iOS" }] }
        ],
        "activity": [
            { "type": "first_seen", "dateCreated": "2026-12-26T16:30:00Z" }
        ]
    })
}

pub(crate) fn issue_1002_json() -> Value {
    json!({
        "id": "1002",
        "shortId": "SUDOKU-1B",
        "title": "TimeoutError: Sync request exceeded 10s",
        "culprit": "com.acme.sudoku.SyncClient.fetch",
        "permalink": "https://us.sentry.io/organizations/acme/issues/1002/",
        "level": "warning",
        "status": "unresolved",
        "substatus": "ongoing",
        "platform": "swift",
        "firstSeen": "2026-12-26T16:50:00Z",
        "lastSeen": "2026-12-26T16:58:00Z",
        "count": "12",
        "userCount": 4,
        "metadata": {
            "type": "TimeoutError",
            "value": "Sync request exceeded 10s"
        },
        "tags": [{ "key": "environment", "topValues": [{ "value": "staging" }] }],
        "activity": []
    })
}

pub(crate) fn issue_2001_oversized_json() -> Value {
    json!({
        "id": "2001",
        "shortId": "SUDOKU-2A",
        "title": "OversizedCrash: huge payload",
        "culprit": "com.acme.sudoku.BigDump.run",
        "permalink": "https://us.sentry.io/organizations/acme/issues/2001/",
        "level": "error",
        "status": "unresolved",
        "substatus": "ongoing",
        "platform": "rust",
        "firstSeen": "2026-12-26T16:55:00Z",
        "lastSeen": "2026-12-26T17:00:00Z",
        "count": "75",
        "userCount": 14,
        "metadata": {
            "type": "OversizedCrash",
            "value": "Huge payload crash"
        },
        "tags": [{ "key": "environment", "topValues": [{ "value": "staging" }] }],
        "activity": []
    })
}

pub(crate) fn issue_3001_regressed_json() -> Value {
    json!({
        "id": "3001",
        "shortId": "SUDOKU-3R",
        "title": "IndexOutOfBounds: Grid cell index 81",
        "culprit": "com.acme.sudoku.Board.cellAt",
        "permalink": "https://us.sentry.io/organizations/acme/issues/3001/",
        "level": "error",
        "status": "unresolved",
        "substatus": "regressed",
        "platform": "swift",
        "firstSeen": "2026-12-20T10:00:00Z",
        "lastSeen": "2026-12-26T17:45:00Z",
        "count": "25",
        "userCount": 8,
        "metadata": {
            "type": "IndexOutOfBounds",
            "value": "Grid cell index 81"
        },
        "tags": [{ "key": "environment", "topValues": [{ "value": "production" }] }],
        "activity": [
            { "type": "set_resolved_in_commit", "dateCreated": "2026-12-22T09:00:00Z" },
            { "type": "set_unresolved", "dateCreated": "2026-12-26T17:45:00Z" }
        ]
    })
}

pub(crate) fn oversized_attachments_json() -> Value {
    json!([
        {
            "id": "att-ok",
            "name": "screenshot.png",
            "mimetype": "image/png",
            "size": 128
        },
        {
            "id": "att-big",
            "name": "crash.dmp",
            "mimetype": "application/octet-stream",
            "size": 4096
        },
        {
            "id": "att-denied",
            "name": "restricted.log",
            "mimetype": "text/plain",
            "size": 64
        },
        {
            "id": "att-evil",
            "name": "external.png",
            "mimetype": "image/png",
            "size": 64,
            "downloadUrl": "https://evil.example.com/pwn.png"
        }
    ])
}
