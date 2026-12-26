//! Recorded Sentry API v0 event JSON fixtures (recommended, latest, oversized).

use serde_json::{Value, json};

pub(crate) fn recommended_event_json() -> Value {
    json!({
        "eventID": "evt-rec-1001",
        "id": "evt-rec-1001",
        "title": "NullPointerException: Daily puzzle loader failed",
        "message": "NullPointerException: Daily puzzle loader failed",
        "culprit": "com.acme.sudoku.PuzzleLoader.loadDaily",
        "platform": "swift",
        "dateCreated": "2026-12-26T16:45:00Z",
        "release": { "version": "com.acme.sudoku@2.4.0+112" },
        "tags": [
            { "key": "environment", "value": "production" },
            { "key": "level", "value": "fatal" },
            { "key": "release", "value": "com.acme.sudoku@2.4.0+112" }
        ],
        "contexts": {
            "os": { "name": "iOS", "version": "18.2" },
            "device": { "name": "iPhone 16 Pro", "model": "iPhone17,1" },
            "app": { "app_name": "Sudoku", "app_version": "2.4.0" },
            "runtime": { "name": "Swift", "version": "6.0" },
            "browser": { "name": "WebKit", "version": "619.1" }
        },
        "user": { "id": "usr-42", "username": "player42" },
        "entries": recommended_event_entries()
    })
}

fn recommended_event_entries() -> Value {
    json!([
        recommended_exception_entry(),
        recommended_breadcrumbs_entry(),
        {
            "type": "request",
            "data": {
                "method": "GET",
                "url": "https://api.example.invalid/daily/2026-12-26"
            }
        }
    ])
}

fn recommended_exception_entry() -> Value {
    json!({
        "type": "exception",
        "data": {
            "values": [{
                "type": "NullPointerException",
                "value": "Attempt to unwrap nil daily board payload",
                "stacktrace": {
                    "frames": [
                        {
                            "filename": "Foundation/JSONDecoder.swift",
                            "absPath": "/SDK/Foundation/JSONDecoder.swift",
                            "function": "JSONDecoder.decode",
                            "lineNo": 84,
                            "colNo": 12,
                            "inApp": false
                        },
                        {
                            "filename": "Sources/Sudoku/PuzzleLoader.swift",
                            "absPath": "/app/Sources/Sudoku/PuzzleLoader.swift",
                            "function": "PuzzleLoader.loadDaily",
                            "lineNo": 142,
                            "colNo": 9,
                            "inApp": true
                        }
                    ]
                }
            }]
        }
    })
}

fn recommended_breadcrumbs_entry() -> Value {
    json!({
        "type": "breadcrumbs",
        "data": {
            "values": [
                {
                    "timestamp": "2026-12-26T16:44:55Z",
                    "category": "navigation",
                    "type": "navigation",
                    "level": "info",
                    "message": "Opened Daily Challenge screen",
                    "data": { "from": "Home", "to": "Daily" }
                },
                {
                    "timestamp": "2026-12-26T16:44:59Z",
                    "category": "http",
                    "type": "http",
                    "level": "warning",
                    "message": "GET /daily/2026-12-26 returned empty body",
                    "data": { "status_code": 200 }
                }
            ]
        }
    })
}

pub(crate) fn latest_event_json() -> Value {
    json!({
        "eventID": "evt-lat-1002",
        "id": "evt-lat-1002",
        "title": "NullPointerException: Daily puzzle loader failed",
        "culprit": "com.acme.sudoku.PuzzleLoader.loadDaily",
        "platform": "swift",
        "dateCreated": "2026-12-26T17:10:00Z",
        "release": { "version": "com.acme.sudoku@2.4.1+113" },
        "tags": [
            { "key": "environment", "value": "production" },
            { "key": "level", "value": "fatal" }
        ],
        "contexts": {
            "os": { "name": "iOS", "version": "18.2" }
        },
        "entries": []
    })
}

pub(crate) fn oversized_event_json() -> Value {
    let huge_msg = "X".repeat(72 * 1024);
    json!({
        "eventID": "evt-big-2001",
        "id": "evt-big-2001",
        "title": "OversizedCrash: huge payload",
        "culprit": "com.acme.sudoku.BigDump.run",
        "platform": "rust",
        "dateCreated": "2026-12-26T17:00:00Z",
        "tags": [{ "key": "environment", "value": "staging" }],
        "contexts": {
            "os": { "name": "Linux", "version": "6.12" },
            "runtime": { "name": "rustc", "version": "1.96" }
        },
        "entries": [{
            "type": "exception",
            "data": {
                "values": [{
                    "type": "OversizedCrash",
                    "value": huge_msg,
                    "stacktrace": {
                        "frames": [{
                            "filename": "src/big_dump.rs",
                            "function": "big_dump::run",
                            "lineNo": 77,
                            "inApp": true
                        }]
                    }
                }]
            }
        }]
    })
}
