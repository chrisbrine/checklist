//! Recorded Gitea REST `/api/v1` JSON fixtures used by the in-process fake server.

use serde_json::{Value, json};

pub(crate) const GITEA_HOST: &str = "git.nalgrove.home.arpa";
pub(crate) const PRIMARY_SCOPE_ID: &str = "chris/sudoku";
pub(crate) const RATE_LIMITED_SCOPE_ID: &str = "chris/throttled";

pub(crate) const TOKEN_VALID: &str = "gitea-valid-bot-token-001";
pub(crate) const TOKEN_REJECTED: &str = "gitea-rejected-token-002";
pub(crate) const TOKEN_EXPIRED: &str = "gitea-expired-token-003";
pub(crate) const TOKEN_MISSING_SCOPES: &str = "gitea-missing-scopes-004";

pub(crate) fn user_fixture() -> Value {
    json!({
        "id": 42,
        "login": "checklist-bot",
        "full_name": "Checklist Bot",
        "email": "checklist-bot@nalgrove.home.arpa",
        "user_type": 3
    })
}

pub(crate) fn repo_fixtures() -> Vec<Value> {
    vec![
        json!({
            "id": 101,
            "name": "sudoku",
            "full_name": PRIMARY_SCOPE_ID,
            "private": true,
            "internal": false,
            "html_url": format!("https://{GITEA_HOST}/{PRIMARY_SCOPE_ID}")
        }),
        json!({
            "id": 102,
            "name": "public-docs",
            "full_name": "chris/public-docs",
            "private": false,
            "internal": false,
            "html_url": format!("https://{GITEA_HOST}/chris/public-docs")
        }),
    ]
}

pub(crate) fn primary_issue_11() -> Value {
    let body = "\
### Steps to reproduce\n\
1. Open the daily puzzle\n\
2. Tap hint twice\n\n\
### Expected\n\
Hint highlights one cell.\n\n\
### Actual\n\
App freezes for two seconds.\n\n\
### Platform\n\
macOS 15.2\n\n\
### Build\n\
2.1.0-rc1\n\n\
### Screenshots\n\
![inline](https://git.nalgrove.home.arpa/attachments/small.png)";
    json!({
        "id": 1011,
        "number": 11,
        "title": "Daily puzzle hint freezes UI",
        "body": body,
        "state": "open",
        "html_url": format!("https://{GITEA_HOST}/{PRIMARY_SCOPE_ID}/issues/11"),
        "user": { "id": 6, "login": "chris", "full_name": "Chris" },
        "labels": [
            { "id": 1, "name": "bug" },
            { "id": 2, "name": "priority:high" }
        ],
        "assignees": [
            { "id": 7, "login": "alex", "full_name": "Alex Dev" }
        ],
        "milestone": { "id": 3, "title": "v2.1" },
        "comments": 1,
        "created_at": "2026-12-25T16:00:00Z",
        "updated_at": "2026-12-26T04:00:00Z",
        "pull_request": null,
        "repository": { "full_name": PRIMARY_SCOPE_ID },
        "assets": []
    })
}

pub(crate) fn primary_issue_12() -> Value {
    json!({
        "id": 1012,
        "number": 12,
        "title": "Clarify dark-mode grid contrast",
        "body": "Should dark mode use 3:1 or 4.5:1 borders?",
        "state": "open",
        "html_url": format!("https://{GITEA_HOST}/{PRIMARY_SCOPE_ID}/issues/12"),
        "user": { "id": 6, "login": "chris", "full_name": "Chris" },
        "labels": [
            { "id": 4, "name": "question" },
            { "id": 5, "name": "priority:low" }
        ],
        "assignees": null,
        "milestone": null,
        "comments": 0,
        "created_at": "2026-12-25T18:00:00Z",
        "updated_at": "2026-12-26T05:00:00Z",
        "pull_request": null,
        "repository": { "full_name": PRIMARY_SCOPE_ID }
    })
}

pub(crate) fn pull_request_13() -> Value {
    json!({
        "id": 1013,
        "number": 13,
        "title": "WIP: refactor solver",
        "body": "Pull request that must never appear in issue intake.",
        "state": "open",
        "html_url": format!("https://{GITEA_HOST}/{PRIMARY_SCOPE_ID}/pulls/13"),
        "user": { "id": 6, "login": "chris", "full_name": "Chris" },
        "labels": [],
        "assignees": null,
        "milestone": null,
        "comments": 0,
        "created_at": "2026-12-25T19:00:00Z",
        "updated_at": "2026-12-26T06:00:00Z",
        "pull_request": { "merged": false, "merged_at": null },
        "repository": { "full_name": PRIMARY_SCOPE_ID }
    })
}

pub(crate) fn oversized_issue_14() -> Value {
    let filler = "Gitea diagnostic trace line with repeated details.\n".repeat(1_500);
    let body = format!(
        "{filler}\n\
![ok](https://{GITEA_HOST}/attachments/small.png)\n\
![huge](https://{GITEA_HOST}/attachments/huge.bin)\n\
![denied](https://{GITEA_HOST}/attachments/denied.zip)\n\
![external](https://cdn.evil.example/external.png)"
    );
    json!({
        "id": 1014,
        "number": 14,
        "title": "Oversized log dump with mixed attachments",
        "body": body,
        "state": "open",
        "html_url": format!("https://{GITEA_HOST}/{PRIMARY_SCOPE_ID}/issues/14"),
        "user": { "id": 6, "login": "chris", "full_name": "Chris" },
        "labels": [{ "id": 1, "name": "bug" }],
        "assignees": [],
        "milestone": null,
        "comments": 0,
        "created_at": "2026-12-25T20:00:00Z",
        "updated_at": "2026-12-26T06:30:00Z",
        "pull_request": null,
        "repository": { "full_name": PRIMARY_SCOPE_ID }
    })
}

fn simple_open_issue(id: u64, number: u64, title: &str, body: &str, scope: &str) -> Value {
    json!({
        "id": id,
        "number": number,
        "title": title,
        "body": body,
        "state": "open",
        "html_url": format!("https://{GITEA_HOST}/{scope}/issues/{number}"),
        "user": { "id": 6, "login": "chris", "full_name": "Chris" },
        "labels": [],
        "assignees": [],
        "milestone": null,
        "comments": 0,
        "created_at": "2026-12-25T21:00:00Z",
        "updated_at": "2026-12-26T07:00:00Z",
        "pull_request": null,
        "repository": { "full_name": scope }
    })
}

pub(crate) fn action_issue_15() -> Value {
    simple_open_issue(
        1015,
        15,
        "Outbox write-back target issue",
        "Exercises idempotent comment, close and reopen actions.",
        PRIMARY_SCOPE_ID,
    )
}

pub(crate) fn transferred_issue_98() -> Value {
    simple_open_issue(
        1098,
        98,
        "Moved to another repo",
        "Transferred out of scope.",
        "chris/other-repo",
    )
}

pub(crate) fn issue_11_comments() -> Vec<Value> {
    vec![json!({
        "id": 5001,
        "body": "Attached crash log from latest beta.",
        "user": { "id": 7, "login": "alex", "full_name": "Alex Dev" },
        "created_at": "2026-12-26T01:00:00Z",
        "updated_at": "2026-12-26T01:05:00Z",
        "assets": []
    })]
}

pub(crate) fn issue_11_timeline() -> Vec<Value> {
    vec![
        json!({
            "id": 6001,
            "type": "commit_ref",
            "user": { "id": 7, "login": "alex", "full_name": "Alex Dev" },
            "created_at": "2026-12-26T02:00:00Z",
            "ref_commit_sha": "deadbeef1234",
            "html_url": format!("https://{GITEA_HOST}/{PRIMARY_SCOPE_ID}/commit/deadbeef1234")
        }),
        json!({
            "id": 6002,
            "type": "pull_ref",
            "user": { "id": 6, "login": "chris", "full_name": "Chris" },
            "created_at": "2026-12-26T02:30:00Z",
            "ref_issue": {
                "number": 13,
                "html_url": format!("https://{GITEA_HOST}/{PRIMARY_SCOPE_ID}/pulls/13"),
                "pull_request": { "merged": false },
                "repository": { "full_name": PRIMARY_SCOPE_ID }
            }
        }),
    ]
}

pub(crate) fn issue_11_assets() -> Vec<Value> {
    vec![json!({
        "id": 7001,
        "name": "crash.log",
        "size": 24,
        "browser_download_url": format!("https://{GITEA_HOST}/attachments/crash.log"),
        "mime_type": "text/plain"
    })]
}
