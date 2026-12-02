import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class ActivityCases: XCTestCase {
    func test3F() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3F_RUN"] else {
            throw XCTSkip("Run with a disposable 3F fixture directory")
        }
        let root = URL(fileURLWithPath: path, isDirectory: true)
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(with:
            Data(contentsOf: root.appendingPathComponent("scenarios.json"))) as? JSON)
        var observed: JSON = [:]
        let selected = ProcessInfo.processInfo.environment["CHECKLIST_3F_CASE"]
        for name in expected.keys.sorted() where selected == nil || selected == name {
            let fixture = try ActivityReference(root.appendingPathComponent(name, isDirectory: true))
            defer { try? fixture.router.closeStore() }
            let result = try fixture.run(name)
            XCTAssertEqual(try jsonString(result), try jsonString(try XCTUnwrap(expected[name])), name)
            observed[name] = result
        }
        XCTAssertFalse(observed.isEmpty)
        try JSONSerialization.data(withJSONObject: observed, options: [.sortedKeys])
            .write(to: root.appendingPathComponent("observed.json"), options: .withoutOverwriting)
    }
}

private final class ActivityReference {
    let router: CommandRouter
    let owner = Caller(role: "owner", installation: "fixture-owner", projectIDs: [])
    let workspace: URL
    let project: String
    let epic: String

    init(_ root: URL) throws {
        let workspace = root.appendingPathComponent("workspace", isDirectory: true)
        let store = root.appendingPathComponent("store", isDirectory: true)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: store, withIntermediateDirectories: false)
        let router = try CommandRouter(root: store)
        self.router = router
        let project = try Self.invoke(router, "project_create", [
            "name": "Activity fixture", "key_prefix": "AF", "root_path": workspace.path
        ], owner)
        self.project = try XCTUnwrap(project["id"] as? String)
        self.workspace = URL(fileURLWithPath: try XCTUnwrap(project["root_path"] as? String), isDirectory: true)
        let epic = try Self.invoke(router, "epic_create", ["project_id": self.project, "name": "Activity"], owner)
        self.epic = try XCTUnwrap(epic["id"] as? String)
    }

    private static func invoke(_ router: CommandRouter, _ method: String, _ fields: JSON, _ caller: Caller) throws -> JSON {
        var args = fields
        if !CommandRouter.readMethods.contains(method) { args["command_id"] = uuid() }
        let wire = try router.handle(method: method, params: args, caller: caller)
        if let error = wire["error"] as? JSON {
            throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
        }
        return try XCTUnwrap(wire["data"] as? JSON, method)
    }

    private func call(_ method: String, _ fields: JSON = [:], caller: Caller? = nil, scoped: Bool = true) throws -> JSON {
        var fields = fields
        if scoped { fields["project_id"] = project }
        return try Self.invoke(router, method, fields, caller ?? owner)
    }

    private func resultCode(_ action: () throws -> JSON) throws -> String {
        do { _ = try action() }
        catch let error as CoreError { return error.code }
        XCTFail("Expected refusal")
        return "UNEXPECTED_SUCCESS"
    }

    private func worker() throws -> Caller {
        let sid = uuid()
        let installation = "activity-worker"
        let domain = "codex:\(installation)"
        _ = try call("session_register", ["session_id": sid, "installation": installation,
            "provider": "codex", "role": "worker", "workspace": workspace.path, "execution_domain": domain])
        return Caller(role: "worker", installation: installation, projectIDs: [project],
                      sessionID: sid, workspace: workspace.path, executionDomain: domain)
    }

    private func task() throws -> JSON {
        let draft = try call("task_create", ["title": "Fixture", "brief": "Synthetic activity", "epic_id": epic])
        return try call("task_edit", ["task_id": draft["id"]!, "expected_revision": draft["revision"]!,
                                     "patch": ["readiness": "ready"]])
    }

    private func insert(_ labels: [(String, String)], task: String) throws {
        try router.dbQueue.write { db in
            for (kind, at) in labels {
                try db.execute(sql: "INSERT INTO events(id,project_id,entity_id,actor,kind,occurred_at,data) VALUES(?,?,?,?,?,?,'{}')",
                    arguments: [uuid(), project, task, owner.principal, kind, at])
            }
        }
    }

    private func kinds(_ page: JSON) throws -> [String] {
        try XCTUnwrap(page["events"] as? [JSON]).map { try XCTUnwrap($0["kind"] as? String) }
    }

    private func history(_ task: String, cursor: String? = nil, limit: Int = 200, caller: Caller? = nil) throws -> JSON {
        var args: JSON = ["task_id": task, "limit": limit]
        if let cursor { args["cursor"] = cursor }
        return try call("history_list", args, caller: caller)
    }

    private func cursor(_ page: JSON, key: String = "next_cursor") throws -> String {
        try XCTUnwrap(page[key] as? String)
    }

    func run(_ name: String) throws -> JSON {
        switch name {
        case "boundaries": return try boundaries()
        case "hole": return try hole()
        case "designation": return try designation()
        case "health": return try health()
        case "health_closure_orders":
            return ["reply_first": try healthClosure(observeFirst: false),
                    "observation_first": try healthClosure(observeFirst: true)]
        case "history_corrected": return try historyRevisions(retract: false)
        case "history_retracted": return try historyRevisions(retract: true)
        case "history_large_revisions": return try historyLargeRevisions()
        default: throw CoreError("INVALID_FIXTURE", name)
        }
    }

    private func boundaries() throws -> JSON {
        let taskID = try XCTUnwrap(try task()["id"] as? String)
        let before = try cursor(try history(taskID))
        let changes = try call("changes_wait", caller: owner, scoped: false)
        let start = try cursor(changes, key: "event_cursor")
        try insert([("first", "2026-01-31T23:59:59Z"), ("second", "2026-02-01T00:00:00Z")], task: taskID)
        let first = try history(taskID, cursor: before, limit: 1)
        XCTAssertEqual(first["has_more"] as? Bool, true)
        try insert([("backdated", "2026-01-01T00:00:00Z")], task: taskID)
        let rest = try history(taskID, cursor: cursor(first))
        let empty = try history(taskID, cursor: cursor(rest))
        let stream = try call("changes_wait", ["cursor": start], scoped: false)
        XCTAssertEqual(stream["changed"] as? Bool, true)
        let stable = try call("changes_wait", ["cursor": cursor(stream, key: "event_cursor")], scoped: false)
        try insert([("later", "2026-02-02T00:00:00Z")], task: taskID)
        let later = try call("changes_wait", ["cursor": cursor(stable, key: "event_cursor")], scoped: false)
        let foreign = try XCTUnwrap(try task()["id"] as? String)
        let events = try XCTUnwrap(rest["events"] as? [JSON])
        return ["first_page": try kinds(first), "resumed": try kinds(rest),
                "caught_up": try kinds(empty).isEmpty && stable["changed"] as? Bool == false,
                "cursor_subject": try resultCode { try history(foreign, cursor: cursor(first)) },
                "change_after_empty_page": later["changed"] as? Bool == true,
                "opaque": rest["next_cursor"] is String && events.allSatisfy { $0["seq"] == nil }]
    }

    private func hole() throws -> JSON {
        let taskID = try XCTUnwrap(try task()["id"] as? String)
        let start = try cursor(try history(taskID))
        try insert([("prefix", "2026-02-01T00:00:00Z"), ("newer", "2026-02-01T00:00:01Z"),
                    ("late", "2026-01-31T23:59:59Z")], task: taskID)
        let before = try kinds(history(taskID, cursor: start))
        try router.dbQueue.write { db in
            try db.execute(sql: "DELETE FROM events WHERE project_id=? AND entity_id=? AND kind='late'",
                           arguments: [project, taskID])
        }
        let after = try kinds(history(taskID, cursor: start))
        return ["before": before, "after": after]
    }

    private func designation() throws -> JSON {
        let agent = try worker()
        let taskID = try XCTUnwrap(try task()["id"] as? String)
        _ = try call("checklist_orchestrator_set", ["action":"designate", "expected_revision":0,
                                                    "session_id":try XCTUnwrap(agent.sessionID)], scoped: false)
        let first = try history(taskID, limit: 1, caller: agent)
        // changes_wait is an internal service route for this worker in Swift.
        // Exercise its live scope and cursor rules in the reference transaction.
        func internalChanges(_ args: JSON) throws -> JSON {
            try router.dbQueue.read { db in
                try router.dispatch(db, method: "changes_wait", p: args, c: agent)
            }
        }
        let stream = try internalChanges([:])
        _ = try call("checklist_orchestrator_set", ["action":"revoke", "expected_revision":1], scoped: false)
        return ["old_history":try resultCode { try history(taskID, cursor: cursor(first), caller: agent) },
                "old_stream":try resultCode {
                    try internalChanges(["cursor":cursor(stream, key:"event_cursor")])
                },
                "home_readable":try !kinds(history(taskID, caller: agent)).isEmpty]
    }

    private func historyRevisions(retract: Bool) throws -> JSON {
        let taskID = try XCTUnwrap(try task()["id"] as? String)
        let foreignID = try XCTUnwrap(try task()["id"] as? String)
        let original = try call("message_send", ["task_id":taskID, "body":"Original note"])
        let unrelated = try call("message_send", ["task_id":foreignID, "body":"Unrelated note"])
        let originalID = try XCTUnwrap(original["id"] as? String)
        let before = try cursor(try history(taskID))
        let reference = try jsonString(["message_id":originalID, "reply_id":try XCTUnwrap(unrelated["id"])])
        try router.dbQueue.write { db in
            try db.execute(sql: "INSERT INTO events(id,project_id,entity_id,actor,kind,occurred_at,data) VALUES(?,?,?,?,?,?,?)",
                           arguments: [uuid(), project, taskID, owner.principal, "message_saved", "2026-02-01T00:00:00Z", reference])
        }
        let content: JSON = ["schema_version":1, "blocks":[
            ["block_id":"revision", "type":"markdown", "fallback":"Correction 1"]
        ]]
        for index in 1...(retract ? 12 : 1) {
            let withdraw = retract && index == 2
            var fields: JSON = ["task_id":taskID, "correction_of":originalID,
                                "kind":withdraw ? "retraction" : "correction",
                                "body":withdraw ? "Withdrawn" : "Correction \(index)"]
            if index == 1 { fields["content"] = content }
            _ = try call("message_send", fields)
        }
        let first = try history(taskID, cursor: before, limit: 1)
        let messages = try XCTUnwrap(first["messages"] as? [JSON])
        XCTAssertEqual(messages.count, 1)
        let note = try XCTUnwrap(messages.first)
        XCTAssertEqual(note["body"] as? String, "Original note")
        let revisions = try XCTUnwrap(note["note_revisions"] as? [JSON])
        XCTAssertTrue(revisions.allSatisfy { ($0["correction_of"] as? String) == originalID })
        let next = try history(taskID, cursor: cursor(first), limit: 1)
        let correction = try XCTUnwrap((next["messages"] as? [JSON])?.first)
        XCTAssertEqual(correction["correction_of"] as? String, originalID)
        XCTAssertEqual(correction["note_revision_count"] as? Int, 0)
        XCTAssertEqual((correction["note_revisions"] as? [JSON])?.count, 0)
        XCTAssertEqual(correction["note_revisions_truncated"] as? Bool, false)
        if !retract {
            let rich = try XCTUnwrap(revisions.first)
            XCTAssertEqual(try jsonString(XCTUnwrap(rich["content"])), try jsonString(content))
            XCTAssertEqual(rich["content_digest"] as? String, correction["content_digest"] as? String)
            XCTAssertEqual(rich["content_schema_version"] as? Int, correction["content_schema_version"] as? Int)
        }
        return ["state":try XCTUnwrap(note["note_revision_state"]), "count":try XCTUnwrap(note["note_revision_count"]),
                "truncated":try XCTUnwrap(note["note_revisions_truncated"]), "has_more":try XCTUnwrap(first["has_more"]),
                "revision_text":try revisions.map { try XCTUnwrap($0["body"] as? String) },
                "correction_state":try XCTUnwrap(correction["note_revision_state"]),
                "content":try XCTUnwrap(correction["content"]), "content_schema_version":try XCTUnwrap(correction["content_schema_version"]),
                "content_digest":try XCTUnwrap(correction["content_digest"])]
    }

    private func historyLargeRevisions() throws -> JSON {
        let taskID = try XCTUnwrap(try task()["id"] as? String)
        let original = try call("message_send", ["task_id": taskID, "body": "Original note"])
        let originalID = try XCTUnwrap(original["id"] as? String)
        let before = try cursor(try history(taskID))
        let reference = try jsonString(["message_id": originalID])
        try router.dbQueue.write { db in
            try db.execute(sql: "INSERT INTO events(id,project_id,entity_id,actor,kind,occurred_at,data) VALUES(?,?,?,?,?,?,?)",
                           arguments: [uuid(), project, taskID, owner.principal, "message_saved", "2026-02-01T00:00:00Z", reference])
        }
        let bodies = "abcde".map { String(repeating: String($0), count: 60_000) }
        let corrections = try bodies.map { body in
            try call("message_send", ["task_id": taskID, "kind": "correction", "correction_of": originalID, "body": body])
        }
        let page = try history(taskID, cursor: before, limit: 1)
        XCTAssertEqual((page["events"] as? [JSON])?.count, 1)
        let messages = try XCTUnwrap(page["messages"] as? [JSON])
        XCTAssertEqual(messages.count, 1)
        let note = try XCTUnwrap(messages.first)
        XCTAssertEqual(note["id"] as? String, originalID)
        XCTAssertEqual(note["body"] as? String, "Original note")
        let revisions = try XCTUnwrap(note["note_revisions"] as? [JSON])
        let revisionBodies = try revisions.map { try XCTUnwrap($0["body"] as? String) }
        XCTAssertEqual(revisionBodies, bodies)
        XCTAssertEqual(revisions.compactMap { $0["id"] as? String }, corrections.compactMap { $0["id"] as? String })
        XCTAssertTrue(revisions.allSatisfy { ($0["correction_of"] as? String) == originalID })
        let next = try history(taskID, cursor: cursor(page), limit: 1)
        XCTAssertEqual((next["events"] as? [JSON])?.count, 1)
        let nextNotes = try XCTUnwrap(next["messages"] as? [JSON])
        XCTAssertEqual(nextNotes.count, 1)
        XCTAssertEqual(nextNotes.first?["body"] as? String, bodies.first)
        return ["state": try XCTUnwrap(note["note_revision_state"]), "count": try XCTUnwrap(note["note_revision_count"]),
                "truncated": try XCTUnwrap(note["note_revisions_truncated"]), "has_more": try XCTUnwrap(page["has_more"]),
                "revision_lengths": revisionBodies.map { $0.utf8.count },
                "next_is_first_correction": nextNotes.first?["id"] as? String == corrections.first?["id"] as? String]
    }

    private func enableHealth() throws {
        let settings = ["enabled":true, "inactivity_minutes":15, "response_grace_minutes":2] as JSON
        let policy = try call("project_settings_get")
        _ = try call("project_settings_save", ["expected_revision":policy["revision"]!, "work_health_settings":settings])
    }

    private func setHealthClock(_ claimID: String, at date: Date, setProjectClock: Bool = false) throws {
        let stamp = ISO8601DateFormatter().string(from: date)
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                var attempt = try router.record(db, claimID, type: "attempt")
                attempt["health_progress_at"] = stamp
                attempt["started_at"] = stamp
                try router.save(db, attempt, type: "attempt")
                if setProjectClock {
                    var savedProject = try router.record(db, project, type: "project")
                    savedProject["work_health_changed_at"] = stamp
                    try router.save(db, savedProject, type: "project")
                }
                return .commit
            }
        }
    }

    private func observeHealth(_ taskID: String, at date: Date) throws -> JSON {
        let result = try router.runWorkHealthChecks(at: date)
        XCTAssertNotEqual(result["deferred"] as? Bool, true)
        return try call("work_health_get", ["task_id": taskID])
    }

    private func health() throws -> JSON {
        try enableHealth()
        let agent = try worker()
        let queued = try task()
        let taskID = try XCTUnwrap(queued["id"] as? String)
        let claim = try call("work_claim", ["task_id":taskID, "expected_revision":queued["revision"]!], caller:agent)
        let claimID = try XCTUnwrap(claim["id"] as? String ?? claim["attempt_id"] as? String)
        let start = Date(timeIntervalSince1970: floor(Date().timeIntervalSince1970))
        try setHealthClock(claimID, at: start, setProjectClock: true)
        func at(_ seconds: Double) throws -> JSON {
            try observeHealth(taskID, at: start.addingTimeInterval(seconds))
        }
        let current = try at(899), request = try at(900), before = try at(1019)
        let silence = try at(1020), repeatRead = try at(1600)
        let ticket = try call("task_get", ["task_id":taskID])
        let deliveries = try XCTUnwrap(request["deliveries"] as? [JSON])
        XCTAssertEqual(deliveries.first?["recipient_session_id"] as? String,agent.sessionID)
        let events = try history(taskID)
        let messages = try XCTUnwrap(events["messages"] as? [JSON])
        let healthNotes = messages.filter { ($0["kind"] as? String) == "work_health" || ($0["id"] as? String) == silence["no_response_note_id"] as? String }
        return ["current":try XCTUnwrap(current["state"]), "request":try XCTUnwrap(request["state"]),
                "before_grace":try XCTUnwrap(before["state"]), "silence":try XCTUnwrap(silence["state"]),
                "stable_request":request["request_id"] as? String == repeatRead["request_id"] as? String,
                "one_silence_note":silence["no_response_note_id"] is String &&
                    silence["no_response_note_id"] as? String == repeatRead["no_response_note_id"] as? String &&
                    healthNotes.count <= 2,
                "same_claim":ticket["active_attempt_id"] as? String == claimID,
                "same_status":try XCTUnwrap(ticket["status_category"]),
                "push_unavailable":deliveries.first?["push_state"] as? String == "unavailable"]
    }

    private func healthClosure(observeFirst: Bool) throws -> JSON {
        try enableHealth()
        let original = try worker()
        let next = try worker()
        let queued = try task()
        let taskID = try XCTUnwrap(queued["id"] as? String)
        func ticket() throws -> JSON { try call("task_get", ["task_id": taskID]) }
        func claim(_ worker: Caller) throws -> JSON {
            try call("work_claim", ["task_id": taskID, "expected_revision": try XCTUnwrap(ticket()["revision"])], caller: worker)
        }
        let attempt = try claim(original)
        let attemptID = try XCTUnwrap(attempt["id"] as? String)
        let start = Date(timeIntervalSince1970: floor(Date().timeIntervalSince1970))
        try setHealthClock(attemptID, at: start, setProjectClock: true)
        let pending = try observeHealth(taskID, at: start.addingTimeInterval(900))
        let requestID = try XCTUnwrap(pending["request_id"] as? String)
        _ = try call("work_release", ["attempt_id": attemptID, "claim_token": try XCTUnwrap(attempt["claim_token"]),
                                      "reason": "Release for the Queued closure fixture"], caller: original)
        XCTAssertEqual(try ticket()["status_category"] as? String, "queued")
        if observeFirst { _ = try observeHealth(taskID, at: start.addingTimeInterval(902)) }
        func reply() throws -> JSON {
            try call("work_health_respond", ["task_id": taskID, "request_id": requestID,
                                             "expected_revision": try XCTUnwrap(ticket()["revision"]),
                                             "progress": "Late progress fixture"], caller: original)
        }
        let first = try reply()
        let inactive = try observeHealth(taskID, at: start.addingTimeInterval(903))
        XCTAssertNil(inactive["request_id"])
        func terminal() throws -> (String, Int) {
            try router.dbQueue.read { db in
                let request = try router.record(db, requestID, type: "message")
                let outcome = try XCTUnwrap((request["health_request"] as? JSON)?["outcome"] as? String)
                let task = try router.record(db, taskID, type: "task")
                let notices = try router.scopedTaskRows(db, type: "message", task: task).filter { message in
                    guard message["kind"] as? String == "work_health", let body = message["body"] as? String else { return false }
                    return body.hasPrefix("Late work health reply to \(requestID) retained.") ||
                        body.hasPrefix("Work health check \(requestID) ended:")
                }
                return (outcome, notices.count)
            }
        }
        let (stored, notices) = try terminal()
        XCTAssertEqual(first["outcome"] as? String, stored)
        XCTAssertEqual(notices, 1)
        let nextAttempt = try XCTUnwrap(try claim(next)["id"] as? String)
        try setHealthClock(nextAttempt, at: start.addingTimeInterval(903))
        _ = try observeHealth(taskID, at: start.addingTimeInterval(904))
        let later = try observeHealth(taskID, at: start.addingTimeInterval(1804))
        let laterID = try XCTUnwrap(later["request_id"] as? String)
        XCTAssertNotEqual(laterID, requestID)
        let replay = try reply()
        XCTAssertEqual(replay["outcome"] as? String, stored)
        XCTAssertEqual(replay["replayed"] as? Bool, true)
        let (afterReplay, afterNotices) = try terminal()
        XCTAssertEqual(afterReplay, stored)
        XCTAssertEqual(afterNotices, notices)
        let after = try call("work_health_get", ["task_id": taskID])
        return ["returned_outcome": try XCTUnwrap(first["outcome"]), "stored_outcome": stored,
                "first_replayed": first["replayed"] as? Bool ?? false, "terminal_notices": notices,
                "later_request_kept": after["request_id"] as? String == laterID]
    }
}
