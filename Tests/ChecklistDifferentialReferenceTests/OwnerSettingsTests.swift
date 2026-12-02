import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class OwnerSettingsTests: XCTestCase {
    func testScriptedSettings() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_DIFFERENTIAL_RUN"] else {
            throw XCTSkip("Run through checklist-difftest compare")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let workspace = run.appendingPathComponent("workspace", isDirectory: true)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: false)
        let store = run.appendingPathComponent("store", isDirectory: true)
        try FileManager.default.createDirectory(at: store, withIntermediateDirectories: false)
        let router = try CommandRouter(root: store)
        let trace = try withStore(router) {
            let input = try Data(contentsOf: run.appendingPathComponent("case.json"))
            let script = try XCTUnwrap(JSONSerialization.jsonObject(with: input) as? JSON)
            return try self.trace(script, router: router, workspace: workspace)
        }
        let bytes = try JSONSerialization.data(withJSONObject: trace)
        try bytes.write(to: run.appendingPathComponent("result.json"), options: .withoutOverwriting)
    }

    private func withStore(_ router: CommandRouter, run: () throws -> JSON) throws -> JSON {
        do {
            let trace = try run()
            try router.closeStore()
            return trace
        } catch {
            try? router.closeStore()
            throw error
        }
    }

    private func trace(_ script: JSON, router: CommandRouter, workspace: URL) throws -> JSON {
        let owner = Caller(role: "owner", installation: "test-owner", projectIDs: [])
        func setup(_ method: String, _ params: JSON) throws -> JSON {
            var input = params
            input["command_id"] = uuid()
            return try data(router.handle(method: method, params: input, caller: owner))
        }
        let project = try setup("project_create", [
            "name": "Differential Fixture", "key_prefix": "DF", "root_path": workspace.path
        ])
        let projectID = try XCTUnwrap(project["id"] as? String)
        let session = uuid()
        _ = try setup("session_register", [
            "project_id": projectID, "session_id": session, "provider": "claude",
            "role": "worker", "label": "Differential Worker"
        ])
        let worker = Caller(role: "worker", installation: "test-worker", projectIDs: [projectID],
                            sessionID: session, workspace: workspace.path)
        let roles = try XCTUnwrap(script["roles"] as? [String: String])
        let steps = try XCTUnwrap(script["steps"] as? [JSON])
        let callers = ["owner": owner, "worker": worker]
        var results: [JSON] = []
        for step in steps {
            let actor = try XCTUnwrap(step["caller"] as? String)
            let role = try XCTUnwrap(roles[actor])
            let caller = try XCTUnwrap(callers[role])
            let method = try XCTUnwrap(step["method"] as? String)
            var params = try XCTUnwrap(step["parameters"] as? JSON)
            // This case refers only to the fixture project in its inputs.
            XCTAssertEqual(params["project_id"] as? [String: String], ["$ref": "project"])
            params["project_id"] = projectID
            let result = try observe(router, caller: caller, method: method, params: params, projectID: projectID)
            results.append(["id": try XCTUnwrap(step["id"] as? String), "result": result])
        }
        return ["project_id": projectID, "steps": results]
    }

    private func observe(_ router: CommandRouter, caller: Caller, method: String, params: JSON,
                         projectID: String) throws -> JSON {
        if method == "project_settings_get" {
            return try settings(data(router.handle(method: method, params: params, caller: caller)), projectID)
        }
        XCTAssertEqual(method, "project_settings_save")
        let previousSequence = try router.dbQueue.read { db in
            try XCTUnwrap(Int.fetchOne(db, sql: "SELECT COALESCE(MAX(seq), 0) FROM events"))
        }
        let commandID = uuid()
        var input = params
        input["command_id"] = commandID
        let reply: JSON
        do {
            reply = try router.handle(method: method, params: input, caller: caller)
        } catch let error as CoreError {
            let count = try router.dbQueue.read { db in
                try Int.fetchOne(db, sql: "SELECT COUNT(*) FROM events WHERE project_id=? AND seq>?",
                                 arguments: [projectID, previousSequence])
            }
            XCTAssertEqual(count, 0)
            return ["code": error.code, "effect": "denied_without_effect"]
        }
        XCTAssertTrue(caller.isOwner, "Worker unexpectedly saved settings")
        XCTAssertEqual(reply["command_id"] as? String, commandID)
        let replyData = try data(reply)
        var result = try settings(replyData, projectID)
        let events = try router.dbQueue.read { db in
            let receipt = try XCTUnwrap(String.fetchOne(
                db, sql: "SELECT result FROM commands WHERE principal=? AND command_id=?",
                arguments: [caller.principal, commandID]
            ))
            let stored = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(receipt.utf8)) as? JSON)
            XCTAssertEqual(stored["command_id"] as? String, commandID)
            XCTAssertEqual(try jsonString(data(stored)), try jsonString(replyData))

            let events = try Row.fetchAll(
                db, sql: "SELECT id, kind, actor, occurred_at, data FROM events WHERE project_id=? AND entity_id=? AND seq>? ORDER BY seq LIMIT 3",
                arguments: [projectID, projectID, previousSequence]
            )
            XCTAssertEqual(events.count, 2)
            let clock = ISO8601DateFormatter()
            return try events.map { row -> JSON in
                XCTAssertEqual(row["actor"] as String, caller.principal)
                let payload = jsonObject(row["data"])
                let origin = try XCTUnwrap(payload["origin"] as? String)
                XCTAssertEqual(origin, "human_ui")
                let kind: String = row["kind"]
                if kind == "policy_updated" {
                    XCTAssertEqual(payload["policy_revision"] as? Int, replyData["policy_revision"] as? Int)
                } else if kind == "project_settings_saved" {
                    XCTAssertEqual(payload["atomic"] as? Bool, true)
                }
                let occurred = try XCTUnwrap(clock.date(from: row["occurred_at"])).timeIntervalSince1970
                return ["id": row["id"] as String, "kind": kind, "occurred_at": Int(occurred)]
            }
        }
        result["command_id"] = commandID
        result["caller"] = caller.role
        result["origin"] = "human_ui"
        result["outcome"] = "succeeded"
        result["events"] = events
        return result
    }

    private func data(_ reply: JSON) throws -> JSON {
        try XCTUnwrap(reply["data"] as? JSON)
    }

    private func settings(_ data: JSON, _ projectID: String) throws -> JSON {
        let id = try XCTUnwrap(data["id"] as? String)
        XCTAssertEqual(id, projectID)
        let policy = try XCTUnwrap(data["policy"] as? JSON)
        return [
            "id": id, "revision": try XCTUnwrap(data["revision"] as? Int),
            "settings_revision": try XCTUnwrap(data["settings_revision"] as? Int),
            "policy_revision": try XCTUnwrap(data["policy_revision"] as? Int),
            "agent_rule_changes": try XCTUnwrap(policy["agent_rule_changes"] as? String)
        ]
    }
}
