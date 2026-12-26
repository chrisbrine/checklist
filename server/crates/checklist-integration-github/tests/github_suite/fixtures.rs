//! Recorded GitHub REST API (`2022-11-28`) JSON fixtures and disposable test RSA keys.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use time::OffsetDateTime;

/// Disposable 2048-bit test RSA private key (PKCS#1 DER, base64) generated solely for offline tests.
const TEST_RSA_PKCS1_DER_B64: &str = concat!(
    "MIIEowIBAAKCAQEAonVuTo8St7ejQupnk/YguIWzt/eh+Gi0kX593q3Akn8U/I7M",
    "Rhkv+DhaIGbdnOwuLnHO7TbUdtk2sUrwJlTDZPbzOBrDEU1jSeJWVXEJu+CcalFZ",
    "t4K3O2qp88HPt2M8qliHeltjfslmCijyvndK7uEDn3uPxk+oYKG0doZTpdPteqDr",
    "D+gqa9u1Sw9BvZ6XlzKcSsHE1IxSeirU8OL/wZPF0ErsWfspTN30l99lSExrSJoS",
    "Sq9TL+xGVb4vlt+ik7uN9YVOG03VlYjf5cKS1Vb3UtQDnW4uINqD7xf9VoMkrYNd",
    "PXV8leo08tAYVzfe0kfvbgu+i31c8ibUKhGdaQIDAQABAoIBAEzT/ht2u+JYHQRb",
    "OCqX/jdlO22n1VhVo/cee8YgI27kXHdnzKDl7nKTq8OhAfLhGqHqPnKeOHIQHTZQ",
    "+ysVcOZBhxokRdXb5DWfrTZw46qO+UmqOSR409Bsi/zzzhiq/JiOj1tE9tORyQjK",
    "/qkmXzCDBySX2ZFuQHGaZ26Z7dsAkkq7bBkp3uooYQcPq0b+8VOTw+zmvVXNc+2r",
    "5fvQ+n6FImbfTnuO6ZvyQCUwN/XcrC5v0Lv3fz8jSEUhfqIe5BrlRO+v/uvVUqK1",
    "59c94pHHoPkETRkUqJt3OyJLJXOUdhCU2Ri8/H1obnGkriU/mI7joUD+NyfO57Ie",
    "dQ1BqxUCgYEA08VfqCBXAJ8hQmG3RPU+uPgeyTb/4riP8dLl01YLtG/HZ9+CTEo6",
    "5deKNXRU7pfXLoRwupx4vDtH5BvYUexZaQTCRAfvsxqPqumgnG/ZfrHhpHpJNGxz",
    "GKI5ybML5Kxe4jCO8GT12+/iQ2BEoZt4c5NhceiUKQ2Gz77SvSAx4N8CgYEAxGOC",
    "PmVx24UnUkwzd609IkprsIManiJF/gVCvvMXJBKOGrArLgari9U+GthfXLHS6bH7",
    "Pg9dV+91cok+p2B0BKFwnPUNS4s11SoZF3eMVnXTHf5WX9YIYHPVXPFNA2OpDrsk",
    "/wiJoOBnlA2K2JbgpnUGr7QbaQD9ZzRibYW74rcCgYEAo0Cyv08/AtGpuBzQRa6x",
    "zbIpOYDWvpb9ELU+Sy84Er9g/6iEL//Ba9I/T3oAx3Xygn/Cz3k0chdZEnaMyorj",
    "Wlw6zms30+CUBHPaRv7Ksiq7AirrKCi6ibD1z5Hhh0WCV+iLKLML/aLt0Hb0MYlC",
    "0AY7xq4/GW6+EITQvM+G5A0CgYAIt5YHaP9VzCJDr+g07rag+AaxrhAXZtQOg3NE",
    "AIxNaJlwK9Ou1lL1AQEhter9tVL0VpcdWRc+mP1wmRDz4v8jWXsjLGlrqgE4tgap",
    "GQBcshwt36U72cdDaMDWwEs31EujwMDSpTFet7dBRhycoo3UNauXTvpMfePBmfyo",
    "eeAuHwKBgEpYnDQGWe7J9omDJfoR7GQRE2VAuIkxvUXkwuAGIDl/crfa6e3e0MwO",
    "oPpRWj2I02jJM4rXh+/rUvxayLPQN/rJcy7yPFpb+56lvFWz4CIy7q48lt/K0a9e",
    "usuleWbn1bQJaljTbwnPMuLnQWdbSAXjr1sjs3msrVkF+iYMv5hF"
);

/// Matching PKCS#8 DER (base64) for the same disposable 2048-bit test RSA key.
const TEST_RSA_PKCS8_DER_B64: &str = concat!(
    "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCidW5OjxK3t6NC",
    "6meT9iC4hbO396H4aLSRfn3ercCSfxT8jsxGGS/4OFogZt2c7C4ucc7tNtR22Tax",
    "SvAmVMNk9vM4GsMRTWNJ4lZVcQm74JxqUVm3grc7aqnzwc+3YzyqWId6W2N+yWYK",
    "KPK+d0ru4QOfe4/GT6hgobR2hlOl0+16oOsP6Cpr27VLD0G9npeXMpxKwcTUjFJ6",
    "KtTw4v/Bk8XQSuxZ+ylM3fSX32VITGtImhJKr1Mv7EZVvi+W36KTu431hU4bTdWV",
    "iN/lwpLVVvdS1AOdbi4g2oPvF/1WgyStg109dXyV6jTy0BhXN97SR+9uC76LfVzy",
    "JtQqEZ1pAgMBAAECggEATNP+G3a74lgdBFs4Kpf+N2U7bafVWFWj9x57xiAjbuRc",
    "d2fMoOXucpOrw6EB8uEaoeo+cp44chAdNlD7KxVw5kGHGiRF1dvkNZ+tNnDjqo75",
    "Sao5JHjT0GyL/PPOGKr8mI6PW0T205HJCMr+qSZfMIMHJJfZkW5AcZpnbpnt2wCS",
    "SrtsGSne6ihhBw+rRv7xU5PD7Oa9Vc1z7avl+9D6foUiZt9Oe47pm/JAJTA39dys",
    "Lm/Qu/d/PyNIRSF+oh7kGuVE76/+69VSorXn1z3ikceg+QRNGRSom3c7Ikslc5R2",
    "EJTZGLz8fWhucaSuJT+YjuOhQP43J87nsh51DUGrFQKBgQDTxV+oIFcAnyFCYbdE",
    "9T64+B7JNv/iuI/x0uXTVgu0b8dn34JMSjrl14o1dFTul9cuhHC6nHi8O0fkG9hR",
    "7FlpBMJEB++zGo+q6aCcb9l+seGkekk0bHMYojnJswvkrF7iMI7wZPXb7+JDYESh",
    "m3hzk2Fx6JQpDYbPvtK9IDHg3wKBgQDEY4I+ZXHbhSdSTDN3rT0iSmuwgxqeIkX+",
    "BUK+8xckEo4asCsuBquL1T4a2F9csdLpsfs+D11X73VyiT6nYHQEoXCc9Q1LizXV",
    "KhkXd4xWddMd/lZf1ghgc9Vc8U0DY6kOuyT/CImg4GeUDYrYluCmdQavtBtpAP1n",
    "NGJthbvitwKBgQCjQLK/Tz8C0am4HNBFrrHNsik5gNa+lv0QtT5LLzgSv2D/qIQv",
    "/8Fr0j9PegDHdfKCf8LPeTRyF1kSdozKiuNaXDrOazfT4JQEc9pG/sqyKrsCKuso",
    "KLqJsPXPkeGHRYJX6Isoswv9ou3QdvQxiULQBjvGrj8Zbr4QhNC8z4bkDQKBgAi3",
    "lgdo/1XMIkOv6DTutqD4BrGuEBdm1A6Dc0QAjE1omXAr067WUvUBASG16v21UvRW",
    "lx1ZFz6Y/XCZEPPi/yNZeyMsaWuqATi2BqkZAFyyHC3fpTvZx0NowNbASzfUS6PA",
    "wNKlMV63t0FGHJyijdQ1q5dO+kx948GZ/Kh54C4fAoGASlicNAZZ7sn2iYMl+hHs",
    "ZBETZUC4iTG9ReTC4AYgOX9yt9rp7d7QzA6g+lFaPYjTaMkziteH7+tS/FrIs9A3",
    "+slzLvI8Wlv7nqW8VbPgIjLurjyW38rRr166y6V5ZufVtAlqWNNvCc8y4udBZ1tI",
    "BeOvWyOzeaytWQX6Jgy/mEU="
);

/// Matching PKCS#1 public key DER (base64) for RS256 signature verification.
const TEST_RSA_PUB1_DER_B64: &str = concat!(
    "MIIBCgKCAQEAonVuTo8St7ejQupnk/YguIWzt/eh+Gi0kX593q3Akn8U/I7MRhkv",
    "+DhaIGbdnOwuLnHO7TbUdtk2sUrwJlTDZPbzOBrDEU1jSeJWVXEJu+CcalFZt4K3",
    "O2qp88HPt2M8qliHeltjfslmCijyvndK7uEDn3uPxk+oYKG0doZTpdPteqDrD+gq",
    "a9u1Sw9BvZ6XlzKcSsHE1IxSeirU8OL/wZPF0ErsWfspTN30l99lSExrSJoSSq9T",
    "L+xGVb4vlt+ik7uN9YVOG03VlYjf5cKS1Vb3UtQDnW4uINqD7xf9VoMkrYNdPXV8",
    "leo08tAYVzfe0kfvbgu+i31c8ibUKhGdaQIDAQAB"
);

pub(crate) fn test_pkcs1_pem() -> String {
    wrap_pem("RSA PRIVATE KEY", TEST_RSA_PKCS1_DER_B64)
}

pub(crate) fn test_pkcs8_pem() -> String {
    wrap_pem("PRIVATE KEY", TEST_RSA_PKCS8_DER_B64)
}

pub(crate) fn test_public_key_der() -> Vec<u8> {
    STANDARD
        .decode(TEST_RSA_PUB1_DER_B64)
        .expect("decode test RSA public key")
}

fn wrap_pem(label: &str, body_b64: &str) -> String {
    format!("-----BEGIN {label}-----\n{body_b64}\n-----END {label}-----\n")
}

pub(crate) fn fixed_time(unix_secs: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(unix_secs).expect("valid unix timestamp")
}

pub(crate) fn repositories() -> Vec<Value> {
    vec![
        json!({
            "id": 1001,
            "full_name": "acme/sudoku",
            "private": false,
            "visibility": "public",
            "html_url": "https://github.com/acme/sudoku"
        }),
        json!({
            "id": 1002,
            "full_name": "acme/internal-tools",
            "private": true,
            "visibility": "private",
            "html_url": "https://github.com/acme/internal-tools"
        }),
        json!({
            "id": 1003,
            "full_name": "acme/rate-limited",
            "private": false,
            "visibility": "public",
            "html_url": "https://github.com/acme/rate-limited"
        }),
    ]
}

pub(crate) fn initial_issues() -> Vec<Value> {
    vec![
        issue_101_bug_form(),
        issue_102_pull_request(),
        issue_103_question(),
        issue_104_oversized(),
        issue_107_typed_without_label(),
    ]
}

fn issue_101_bug_form() -> Value {
    let body = concat!(
        "### Steps to reproduce\n",
        "1. Open daily puzzle\n2. Tap hint\n\n",
        "### Expected\nHint highlights a valid cell.\n\n",
        "### Actual\nApp crashes immediately.\n\n",
        "### Version\n2.4.1 (build 98)\n\n",
        "### Platform\nmacOS 15.2\n\n",
        "### Additional context\n",
        "Screenshot: ![crash](https://github.com/user-attachments/assets/crash-101.png)\n",
        "Legacy: <img src=\"https://user-images.githubusercontent.com/99/legacy.png\">\n",
        "Log: [trace.log](https://objects.githubusercontent.com/assets/trace.log)"
    );
    json!({
        "id": 500101,
        "number": 101,
        "html_url": "https://github.com/acme/sudoku/issues/101",
        "repository_url": "https://api.github.com/repos/acme/sudoku",
        "title": "Crash when tapping hint on daily puzzle",
        "body": body,
        "state": "open",
        "state_reason": null,
        "locked": false,
        "user": { "login": "alice", "name": "Alice Dev", "type": "User" },
        "assignees": [{ "login": "bob", "name": "Bob", "type": "User" }],
        "labels": [{ "name": "bug" }, { "name": "priority:high" }],
        "milestone": { "title": "v2.4" },
        "type": { "name": "Bug" },
        "comments": 2,
        "reactions": { "total_count": 7 },
        "created_at": "2026-12-25T10:00:00Z",
        "updated_at": "2026-12-26T10:05:00Z"
    })
}

fn issue_102_pull_request() -> Value {
    json!({
        "id": 500102,
        "number": 102,
        "html_url": "https://github.com/acme/sudoku/pull/102",
        "repository_url": "https://api.github.com/repos/acme/sudoku",
        "title": "Fix hint crash (PR)",
        "body": "Pull request body",
        "state": "open",
        "state_reason": null,
        "locked": false,
        "user": { "login": "bob", "type": "User" },
        "assignees": [],
        "labels": [{ "name": "bug" }],
        "comments": 0,
        "created_at": "2026-12-25T12:00:00Z",
        "updated_at": "2026-12-26T10:06:00Z",
        "pull_request": {
            "url": "https://api.github.com/repos/acme/sudoku/pulls/102",
            "html_url": "https://github.com/acme/sudoku/pull/102"
        }
    })
}

fn issue_103_question() -> Value {
    json!({
        "id": 500103,
        "number": 103,
        "html_url": "https://github.com/acme/sudoku/issues/103",
        "repository_url": "https://api.github.com/repos/acme/sudoku",
        "title": "How are keyboard shortcuts configured?",
        "body": "Looking for shortcut docs.",
        "state": "open",
        "state_reason": null,
        "locked": false,
        "user": { "login": "carol", "type": "User" },
        "assignees": [],
        "labels": [{ "name": "question" }, { "name": "priority:low" }],
        "comments": 0,
        "created_at": "2026-12-25T15:00:00Z",
        "updated_at": "2026-12-26T10:02:00Z"
    })
}

fn issue_104_oversized() -> Value {
    let huge = "x".repeat(70_000);
    let body = format!(
        "{huge}\n\
        ![ok](https://objects.githubusercontent.com/assets/ok.png)\n\
        ![huge](https://objects.githubusercontent.com/assets/huge.bin)\n\
        ![denied](https://private-user-images.githubusercontent.com/assets/denied.png)\n\
        ![evil](https://evil.example.net/leak.png)"
    );
    json!({
        "id": 500104,
        "number": 104,
        "html_url": "https://github.com/acme/sudoku/issues/104",
        "repository_url": "https://api.github.com/repos/acme/sudoku",
        "title": "Oversized report with mixed attachments",
        "body": body,
        "state": "open",
        "state_reason": null,
        "locked": false,
        "user": { "login": "dave", "type": "User" },
        "assignees": [],
        "labels": [{ "name": "bug" }],
        "comments": 0,
        "created_at": "2026-12-25T16:00:00Z",
        "updated_at": "2026-12-26T10:01:00Z"
    })
}

fn issue_107_typed_without_label() -> Value {
    json!({
        "id": 500107,
        "number": 107,
        "html_url": "https://github.com/acme/sudoku/issues/107",
        "repository_url": "https://api.github.com/repos/acme/sudoku",
        "title": "Typed issue without bug label",
        "body": "### Actual\nTyped via GitHub issue_type.",
        "state": "open",
        "state_reason": null,
        "locked": false,
        "user": { "login": "erin", "type": "User" },
        "assignees": [],
        "labels": [{ "name": "triage" }],
        "type": { "name": "Bug" },
        "comments": 0,
        "created_at": "2026-12-25T16:30:00Z",
        "updated_at": "2026-12-26T09:50:00Z"
    })
}

pub(crate) fn issue_105_transferred() -> Value {
    json!({
        "id": 500105,
        "number": 7,
        "html_url": "https://github.com/other/moved/issues/7",
        "repository_url": "https://api.github.com/repos/other/moved",
        "title": "Transferred out of acme/sudoku",
        "body": "Moved elsewhere.",
        "state": "open",
        "state_reason": null,
        "locked": false,
        "user": { "login": "alice", "type": "User" },
        "assignees": [],
        "labels": [],
        "comments": 0,
        "created_at": "2026-12-24T10:00:00Z",
        "updated_at": "2026-12-26T09:00:00Z"
    })
}

pub(crate) fn initial_comments_101() -> Vec<Value> {
    vec![
        json!({
            "id": 9001,
            "user": { "login": "bob", "type": "User" },
            "body": "Reproduced locally.\n![repro](https://github.com/user-attachments/assets/redirect-ok.png)",
            "created_at": "2026-12-25T11:00:00Z",
            "updated_at": "2026-12-25T11:05:00Z"
        }),
        json!({
            "id": 9002,
            "user": { "login": "checklist[bot]", "type": "Bot" },
            "body": "Tracking note.\n\n<!-- checklist:action:existing-marker-9002 -->",
            "created_at": "2026-12-25T12:00:00Z",
            "updated_at": "2026-12-25T12:00:00Z"
        }),
    ]
}

pub(crate) fn timeline_101() -> Vec<Value> {
    vec![
        json!({
            "event": "cross-referenced",
            "created_at": "2026-12-25T13:00:00Z",
            "actor": { "login": "bob", "type": "User" },
            "source": {
                "issue": {
                    "number": 102,
                    "html_url": "https://github.com/acme/sudoku/pull/102",
                    "repository": {
                        "id": 1001,
                        "full_name": "acme/sudoku",
                        "private": false
                    },
                    "pull_request": {
                        "url": "https://api.github.com/repos/acme/sudoku/pulls/102"
                    }
                }
            }
        }),
        json!({
            "event": "cross-referenced",
            "created_at": "2026-12-25T14:00:00Z",
            "actor": { "login": "alice", "type": "User" },
            "source": {
                "issue": {
                    "number": 88,
                    "html_url": "https://github.com/acme/sudoku/issues/88",
                    "repository": {
                        "id": 1001,
                        "full_name": "acme/sudoku",
                        "private": false
                    }
                }
            }
        }),
        json!({
            "event": "referenced",
            "created_at": "2026-12-25T15:00:00Z",
            "actor": { "login": "bob", "type": "User" },
            "commit_id": "a1b2c3d4e5f6",
            "commit_url": "https://api.github.com/repos/acme/sudoku/commits/a1b2c3d4e5f6"
        }),
    ]
}

pub(crate) fn sub_issues_101() -> Vec<Value> {
    vec![json!({
        "id": 500201,
        "number": 201,
        "html_url": "https://github.com/acme/sudoku/issues/201",
        "repository_url": "https://api.github.com/repos/acme/sudoku",
        "user": { "login": "alice", "type": "User" },
        "created_at": "2026-12-25T16:00:00Z"
    })]
}
