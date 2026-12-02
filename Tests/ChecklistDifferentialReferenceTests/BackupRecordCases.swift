import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class BackupRecordCases: XCTestCase {
    func test3Hb() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3HB_RUN"] else {
            throw XCTSkip("Run with an owned 3Hb fixture directory")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(
            with: Data(contentsOf: run.appendingPathComponent("scenarios.json"))) as? JSON)
        let fixture = try BackupReference(run)
        defer { try? fixture.router.closeStore() }
        var actual = try fixture.recovery()
        let project = try fixture.call("project_create", ["name": "Synthetic backup", "key_prefix": "FIX",
                                                           "root_path": fixture.workspace.path])
        let projectID = try XCTUnwrap(project["id"] as? String)
        actual["consent"] = try fixture.consent(projectID: projectID)
        try actual.merge(fixture.retentionAndRestore(projectID: projectID)) { _, new in new }
        XCTAssertEqual(try jsonString(actual), try jsonString(expected))
        try JSONSerialization.data(withJSONObject: actual, options: [.sortedKeys])
            .write(to: run.appendingPathComponent("observed.json"), options: .withoutOverwriting)
    }
}

private final class BackupReference {
    let owner = Caller(role: "owner", installation: "backup-fixture", projectIDs: [])
    let root: URL
    let workspace: URL
    let router: CommandRouter

    init(_ run: URL) throws {
        root = run.appendingPathComponent("store", isDirectory: true)
        workspace = run.appendingPathComponent("workspace", isDirectory: true)
        for directory in [root, workspace] {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        }
        router = try CommandRouter(root: root)
        try FileManager.default.createDirectory(at: root.appendingPathComponent("backups"), withIntermediateDirectories: true)
    }

    func call(_ method: String, _ input: JSON = [:], caller: Caller? = nil) throws -> JSON {
        var args = input
        if !CommandRouter.readMethods.contains(method) { args["command_id"] = uuid() }
        let reply = try router.handle(method: method, params: args, caller: caller ?? owner)
        if let error = reply["error"] as? JSON {
            throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "",
                            details: error["details"] as? JSON ?? [:])
        }
        return try XCTUnwrap(reply["data"] as? JSON)
    }

    func recovery() throws -> JSON {
        let committed = uuid(), missing = uuid(), digest = hash(Data("fixture intent".utf8))
        let expired = uuid()
        let firstError = CoreError("BACKUP_IO", "Synthetic first backup failure").dictionary
        var identifiers: [String: String] = [:]
        for command in [committed, missing, expired] {
            identifiers[command] = CommandRouter.commandOperationID(principal: owner.principal, command: command)
        }
        try router.dbQueue.write { db in
            for command in [committed, missing, expired] {
                let id = try XCTUnwrap(identifiers[command])
                try router.saveOperation(db, [
                    "operation_id": id, "command_id": command, "principal": owner.principal,
                    "method": "backup_create", "digest": digest, "incarnation": router.incarnation,
                    "state": "failed", "outcome_unknown": true, "recoverable": false,
                    "error": firstError, "finished_at": "2026-01-01T00:00:00Z",
                ])
            }
            for (command, result) in [(committed, try jsonString(["data": ["status": "complete"]])),
                                       (expired, CommandRouter.prunedResult)] {
                try db.execute(sql: "INSERT INTO commands(principal,command_id,digest,result) VALUES(?,?,?,?)",
                               arguments: [owner.principal, command, digest, result])
            }
            try router.recoverCommandOperations(db)
            try router.recoverCommandOperations(db)
        }
        return try router.dbQueue.read { db in
            let success = try XCTUnwrap(router.operationRecord(db, id: identifiers[committed]!))
            let failure = try XCTUnwrap(router.operationRecord(db, id: identifiers[missing]!))
            let retired = try XCTUnwrap(router.operationRecord(db, id: identifiers[expired]!))
            let body = try XCTUnwrap(String.fetchOne(db, sql: "SELECT result FROM commands WHERE principal=? AND command_id=?",
                                                     arguments: [owner.principal, expired]))
            return [
                "committed": ["operation_id_preserved": success["operation_id"] as? String == identifiers[committed],
                              "state": success["state"]!, "expired_body_preserved": CommandRouter.isPrunedResult(jsonObject(body))
                                && retired["state"] as? String == "succeeded"],
                "first_error": ["code": (failure["error"] as? JSON)?["code"] ?? NSNull(),
                                "state": failure["state"]!, "recoverable": failure["recoverable"]!,
                                "finished_at_preserved": failure["finished_at"] as? String == "2026-01-01T00:00:00Z"],
            ]
        }
    }

    func retentionAndRestore(projectID: String) throws -> JSON {
        // A historical managed icon outside this snapshot's root is unavailable.
        let oldIcon = workspace.appendingPathComponent("foreign/icons/absent.png").path
        let icon = try jsonString(["id": uuid(), "sha256": hash(Data("missing icon".utf8))])
        try router.dbQueue.write { db in
            try db.execute(sql: "UPDATE records SET data=json_set(data,'$.icon_path',?,'$.icon_asset',json(?)) WHERE id=?",
                           arguments: [oldIcon, icon, projectID])
        }
        func snapshot(_ name: String, _ capture: String) throws -> JSON {
            let path = root.appendingPathComponent("backups/snapshot-" + name).path
            let data = try call("backup_create", ["path": path])
            let operation = try XCTUnwrap(data["operation_id"] as? String)
            let key = "backup-generation:" + operation
            try router.dbQueue.write { db in
                var receipt = jsonObject(try XCTUnwrap(String.fetchOne(db, sql:"SELECT value FROM metadata WHERE key=?", arguments:[key])))
                var summary = try XCTUnwrap(receipt["summary"] as? JSON)
                summary["captured_at"] = capture
                receipt["summary"] = summary
                try db.execute(sql:"UPDATE metadata SET value=? WHERE key=?", arguments:[try jsonString(receipt),key])
            }
            return data
        }
        let old = try snapshot("old", "2020-01-01T00:00:00Z")
        let newest = try snapshot("new", "2020-01-02T00:00:00Z")
        let path = try XCTUnwrap(old["path"] as? String)
        _ = try call("backup_retention_set", ["newest_count": 1, "daily_days": 0])
        _ = try call("backup_pin", ["path": path, "pinned": true])
        let preview = try call("backup_prune_preview")
        let rows = try XCTUnwrap(preview["snapshots"] as? [JSON])
        func reasons(_ path: String) -> [String] {
            rows.first { $0["path"] as? String == path }?["keep_reasons"] as? [String] ?? []
        }
        let digest = try XCTUnwrap(old["manifest_sha256"] as? String)
        let restore = try call("restore_preview", ["path": path])
        var projects = try XCTUnwrap(restore["projects"] as? [JSON])
        XCTAssertEqual(projects.count, 1)
        XCTAssertEqual(projects[0]["id"] as? String, projectID)
        projects[0]["id"] = ["$ref": "source-project"]
        var unavailable = try XCTUnwrap(restore["unavailable"] as? [JSON])
        XCTAssertEqual(unavailable.count, 1)
        XCTAssertEqual(unavailable[0]["authority"] as? String, "project:" + projectID + ":icon")
        unavailable[0]["authority"] = ["$ref": "source-project-icon"]
        var changed = ""
        do { _ = try call("restore_create", ["path": path, "manifest_sha256": String(repeating: "0", count: 64)]) }
        catch let failure as CoreError { changed = failure.code }
        var observedHold = false
        var budget = StorageSnapshotBudget.production()
        budget.observe = { phase in
            guard phase == "restore_before_publish" else { return }
            let source = URL(fileURLWithPath: path, isDirectory: true)
            do { _ = try StorageBackupUseLease(root: source, exclusive: true) }
            catch let failure as CoreError { observedHold = failure.code == "BACKUP_IN_USE" }
            catch {}
        }
        let restored = try XCTUnwrap(router.executeStorageRestore(
            method: "restore_create", params: ["command_id": uuid(), "path": path, "manifest_sha256": digest],
            caller: owner, budget: budget)["data"] as? JSON)
        return [
            "retention": ["newest_kept": reasons(try XCTUnwrap(newest["path"] as? String)).contains("newest"),
                          "owner_pin_kept": reasons(path).contains("owner_pinned"), "restore_hold_kept": observedHold],
            "restore": ["preview_state": restore["state"]!, "digest_bound": restored["manifest_sha256"] as? String == digest,
                        "project_count": restore["project_count"]!, "projects": projects, "unavailable": unavailable,
                        "changed_digest": changed, "status": restored["status"]!,
                        "isolated_incarnation": restored["store_incarnation"] as? String != router.incarnation,
                        "existing_store_preserved": restored["existing_store_preserved"]!, "dispatch": restored["dispatch"]!],
        ]
    }

    func consent(projectID pid: String) throws -> JSON {
        let epic = try call("epic_create", ["project_id": pid, "name": "Synthetic backup"])
        let ticket = try call("task_create", ["project_id": pid, "epic_id": try XCTUnwrap(epic["id"]), "title": "Synthetic backup"])
        let workerInstallation = "backup-fixture-worker"
        let session = try call("session_register", ["project_id": pid, "label": "Backup fixture worker",
            "provider": "codex", "role": "worker", "installation": workerInstallation, "workspace": workspace.path])
        let worker = Caller(role: "worker", installation: workerInstallation, projectIDs: [pid],
                            sessionID: session["id"] as? String, workspace: workspace.path)
        let request = try call("human_request_create", ["project_id": pid, "task_id": try XCTUnwrap(ticket["id"]),
            "title": "Synthetic retention", "questions": [["id": "rule", "type": "choice", "prompt": "Retention",
                "options": [["id": "proposed", "label": "Newest 3, plus one per day for 3 days"],
                            ["id": "keep", "label": "Keep the current rule"]]]]], caller: worker)
        let requestID = try XCTUnwrap(request["id"] as? String)
        let answer = try call("human_request_answer", ["project_id": pid, "request_id": requestID,
            "expected_revision": try XCTUnwrap(request["revision"]), "answers": [["question_id": "rule", "option_ids": ["proposed"]]]])
        let response = try XCTUnwrap((answer["responses"] as? [JSON])?.last?["id"] as? String)
        let args: JSON = ["project_id": pid, "request_id": requestID, "response_id": response]
        let fresh = try call("backup_retention_apply_answer", args, caller: worker)
        // Model the Swift copy's retained confirmation bound to the source root.
        try router.dbQueue.write { db in
            let key = "backup-retention-settings"
            var settings = jsonObject(try XCTUnwrap(String.fetchOne(db, sql: "SELECT value FROM metadata WHERE key=?", arguments: [key])))
            var confirmation = try XCTUnwrap(settings["owner_confirmation"] as? JSON)
            confirmation["source_root"] = "/synthetic-foreign-store"
            settings["owner_confirmation"] = confirmation
            try db.execute(sql: "UPDATE metadata SET value=? WHERE key=?", arguments: [try jsonString(settings), key])
        }
        var refused = ""
        do { _ = try call("backup_retention_apply_answer", args, caller: worker) }
        catch let failure as CoreError { refused = (failure.details["reason"] as? String) ?? failure.code }
        return ["foreign_answer": refused, "fresh_answer": fresh["status"]!, "newest_count": fresh["newest_count"]!]
    }
}
