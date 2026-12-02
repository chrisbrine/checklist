import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class RetentionCases: XCTestCase {
    func test3Ha() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3HA_RUN"] else {
            throw XCTSkip("Run with a disposable 3Ha fixture directory")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(
            with: Data(contentsOf: run.appendingPathComponent("scenarios.json"))) as? JSON)
        var results: JSON = [:]
        for name in expected.keys.sorted() {
            let fixture = try RetentionReference(run.appendingPathComponent(name, isDirectory: true))
            defer { try? fixture.router.closeStore() }
            let actual: JSON
            switch name {
            case "purge": actual = try fixture.purge()
            case "archive": actual = try fixture.archive()
            case "closed": actual = try fixture.closed()
            case "preview_graph": actual = try fixture.previewGraph()
            default: throw CoreError("INVALID_FIXTURE", name)
            }
            XCTAssertEqual(try jsonString(actual), try jsonString(try XCTUnwrap(expected[name])), name)
            results[name] = actual
        }
        try JSONSerialization.data(withJSONObject: results, options: [.sortedKeys])
            .write(to: run.appendingPathComponent("observed.json"), options: .withoutOverwriting)
    }
}

private final class RetentionReference {
    let router: CommandRouter
    let owner = Caller(role: "owner", installation: "retention-fixture", projectIDs: [])
    let project: String
    let epic: String
    let workspace: URL

    init(_ root: URL) throws {
        workspace = root.appendingPathComponent("workspace", isDirectory: true)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: true)
        let storage = root.appendingPathComponent("store", isDirectory: true)
        try FileManager.default.createDirectory(at: storage, withIntermediateDirectories: false)
        router = try CommandRouter(root: storage)
        let result = try router.handle(method: "project_create", params: [
            "name": "Synthetic retention", "key_prefix": "FIX", "root_path": workspace.path, "command_id": uuid()
        ], caller: owner)
        project = try XCTUnwrap((result["data"] as? JSON)?["id"] as? String)
        let epicReply = try router.handle(method: "epic_create", params: [
            "project_id": project, "name": "Retention fixture", "command_id": uuid()
        ], caller: owner)
        epic = try XCTUnwrap((epicReply["data"] as? JSON)?["id"] as? String)
        let initial = try projectRecord()
        _ = try command("project_settings_save", ["expected_revision": initial["revision"]!,
            "ticket_cleanup": ["done_evidence_enabled": false, "closed_purge_enabled": false, "closed_days": 3]])
    }

    func command(_ method: String, _ args: JSON, commandID: String? = nil) throws -> JSON {
        var fields = args
        fields["project_id"] = project
        if !CommandRouter.readMethods.contains(method) { fields["command_id"] = commandID ?? uuid() }
        let reply = try router.handle(method: method, params: fields, caller: owner)
        if let error = reply["error"] as? JSON {
            throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
        }
        return try XCTUnwrap(reply["data"] as? JSON)
    }

    func refusal(_ action: () throws -> JSON) throws -> String {
        do { _ = try action() }
        catch let error as CoreError { return error.code }
        XCTFail("Expected a refusal")
        return "UNEXPECTED_SUCCESS"
    }

    func write(_ body: (Database) throws -> Void) throws {
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) { try body(db); return .commit }
        }
    }

    func projectRecord() throws -> JSON {
        try router.dbQueue.read { try router.record($0, project, type: "project") }
    }

    func task(_ title: String) throws -> JSON { try command("task_create", ["title": title, "epic_id": epic]) }

    func fields(_ record: JSON) -> JSON {
        ["task_id": record["id"]!, "expected_revision": record["revision"]!]
    }

    func purge() throws -> JSON {
        let source = try task("Purge ticket"), other = try task("Dependent ticket")
        let id = try XCTUnwrap(source["id"] as? String), otherID = try XCTUnwrap(other["id"] as? String)
        _ = try command("task_link", fields(other).merging(["relation": "depends_on", "target_task_id": id]) { _, new in new })
        let noteArgs: JSON = ["task_id": id, "body": "Synthetic private note"]
        let commandID = uuid()
        _ = try command("message_send", noteArgs, commandID: commandID)
        let external = workspace.appendingPathComponent("external.txt")
        try Data("Fixture text".utf8).write(to: external)
        _ = try command("attachment_add", ["task_id": id, "mode": "reference", "path": external.path])
        let shared = uuid()
        try write { db in
            try router.save(db, ["id": shared, "project_id": project, "task_id": id,
                                 "revision": 1, "body": "Synthetic shared evidence"], type: "manifest")
            try router.save(db, ["id": uuid(), "project_id": project, "task_id": otherID,
                                 "revision": 1, "evidence_ref": shared], type: "manifest")
        }
        _ = try command("task_archive", fields(source).merging(["action": "trash"]) { _, new in new })
        let trashed = try command("task_get", ["task_id": id])
        let first = try command("task_purge_preview", fields(trashed))
        _ = try command("message_send", ["task_id": id, "body": "Late fixture note"])
        let stale = try refusal {
            try command("task_purge", fields(trashed).merging(["preview_digest": first["digest"]!]) { _, new in new })
        }
        let request = uuid()
        try write { db in
            try router.save(db, ["id": request, "project_id": project, "task_id": id,
                                 "state": "pending", "revision": 1], type: "request")
        }
        let pending = try refusal { try command("task_purge_preview", fields(trashed)) }
        try write { db in
            var row = try router.record(db, request, type: "request")
            row["state"] = "answered"
            try router.save(db, row, type: "request")
        }
        let preview = try command("task_purge_preview", fields(trashed))
        let epochs = try router.dbQueue.read { db in
            try [CommandOperationPurgeEpoch(db, project: project), CommandOperationPurgeEpoch(db, project: nil),
                 CommandOperationPurgeEpoch(db, project: "foreign-fixture-project")]
        }
        _ = try command("task_purge", fields(trashed).merging(["preview_digest": preview["digest"]!]) { _, new in new })
        let retired = try refusal { try command("message_send", noteArgs, commandID: commandID) }
        return try router.dbQueue.read { db in
            let tombstone = try router.record(db, id, type: "task")
            let fields: Set<String> = ["id","project_id","key","title","revision","purged","purged_at","purged_by","archived","trashed"]
            let incoming = try router.records(db, type: "relation", project: project)
            let notes = try router.records(db, type: "message", project: project)
            let preserved = try router.record(db, shared, type: "manifest")
            return [
                "stale": stale, "pending": pending, "minimal_tombstone": Set(tombstone.keys) == fields,
                "private_records_removed": notes.allSatisfy { ($0["task_id"] as? String) != id },
                "incoming_preserved": incoming.contains { ($0["target_task_id"] as? String) == id },
                "shared_preserved": preserved["id"] as? String == shared,
                "external_not_targeted": try Data(contentsOf: external) == Data("Fixture text".utf8),
                "old_receipt_retired": retired == "COMMAND_RESULT_EXPIRED",
                "publication_barriers": try epochs.map { try $0.changed(in: db) }
            ]
        }
    }

    func previewGraph() throws -> JSON {
        let source = try task("Purge preview graph"), other = try task("Local preview source")
        let targetID = try XCTUnwrap(source["id"] as? String)
        let otherID = try XCTUnwrap(other["id"] as? String)
        let foreignWorkspace = workspace.deletingLastPathComponent().appendingPathComponent("foreign-workspace")
        try FileManager.default.createDirectory(at: foreignWorkspace, withIntermediateDirectories: false)
        func foreign(_ method: String, _ args: JSON) throws -> JSON {
            var params = args
            params["command_id"] = uuid()
            let result = try router.handle(method: method, params: params, caller: owner)
            return try XCTUnwrap(result["data"] as? JSON, "\(method) \(result)")
        }
        let foreignProject = try foreign("project_create", ["name": "Foreign preview source",
            "key_prefix": "PRV", "root_path": foreignWorkspace.path])
        let foreignID = try XCTUnwrap(foreignProject["id"] as? String)
        let foreignEpic = try foreign("epic_create", ["project_id": foreignID, "name": "Synthetic evidence"])
        let foreignTicket = try foreign("task_create", ["project_id": foreignID,
            "epic_id": try XCTUnwrap(foreignEpic["id"]), "title": "Foreign preview source"])
        let foreignTicketID = try XCTUnwrap(foreignTicket["id"] as? String)

        func savePreview(_ db: Database, _ id: String, _ ownerProject: String, _ ticket: String, _ extra: JSON) throws {
            let row: JSON = ["id": id, "project_id": ownerProject, "task_id": ticket,
                             "task_revision": 1, "revision": 1, "cleanup_preview_id": uuid()]
            try router.save(db, row.merging(extra) { _, new in new }, type: "cleanup_preview")
        }
        try write { db in
            for id in ["paired-inline-note", "paired-linked-note", "paired-private-note"] {
                try router.save(db, ["id": id, "project_id": project, "task_id": targetID,
                                     "revision": 1, "body": "Synthetic note"], type: "message")
            }
            try savePreview(db, "paired-inline", project, targetID, [:])
            try savePreview(db, "paired-detached", project, targetID, ["note_id": "paired-linked-note"])
            try savePreview(db, "paired-private", project, targetID, [:])
        }
        _ = try command("task_archive", fields(source).merging(["action": "trash"]) { _, new in new })
        let trashed = try command("task_get", ["task_id": targetID])
        let reviewed = try command("task_purge_preview", fields(trashed))
        try write { db in
            try savePreview(db, "paired-local-source", project, otherID,
                            ["preview": "paired-inline", "note": "paired-inline-note"])
            try savePreview(db, "paired-foreign-source", foreignID, foreignTicketID,
                            ["nested": [["paired-detached": true]]])
            let deep = (0..<128).reduce("paired-private-note-longer" as Any) { value, _ in [value] }
            try savePreview(db, "paired-unrelated-source", foreignID, foreignTicketID,
                            ["deep": deep, "pad": String(repeating: "x", count: 2_100_000)])
        }
        func apply(_ plan: JSON) throws -> JSON {
            try command("task_purge", fields(trashed).merging(["preview_digest": plan["digest"]!]) { _, new in new })
        }
        let stale = try refusal { try apply(reviewed) }
        let revised = try command("task_purge_preview", fields(trashed))
        let applied = try apply(revised)
        let impact = try XCTUnwrap(revised["impact"] as? JSON)
        let counts = try XCTUnwrap(applied["counts"] as? JSON)
        var families = try XCTUnwrap(impact["record_counts"] as? JSON)
        families["note"] = families.removeValue(forKey: "message")
        return try router.dbQueue.read { db in
            let kept = try ["cleanup_preview", "message"].flatMap { type in
                try router.records(db, type: type, project: project)
                    .filter { $0["task_id"] as? String == targetID }
                    .compactMap { $0["id"] as? String }
            }.sorted()
            return ["stale": stale, "record_counts": families, "kept": kept,
                    "removed": counts["removed_records"]!, "shared": counts["retained_shared_records"]!,
                    "counts_match": counts["removed_records"] as? Int == impact["removed_record_count"] as? Int
                        && counts["retained_shared_records"] as? Int == impact["shared_record_count"] as? Int]
        }
    }

    func archive() throws -> JSON {
        let initial = try projectRecord()
        _ = try command("archive_storage_settings", [
            "expected_revision": initial["revision"]!, "settings_revision": initial["settings_revision"]!,
            "archive_storage": ["preset": "clean_large_managed_on_archive", "large_original_bytes": 1, "retained_budget_bytes": 0]
        ])
        let task = try task("Archive ticket"), taskID = try XCTUnwrap(task["id"] as? String)
        let original = workspace.appendingPathComponent("original.txt")
        try Data("original".utf8).write(to: original)
        let managed = try command("attachment_add", ["task_id": taskID, "mode": "managed_copy", "path": original.path])
        _ = try command("attachment_add", ["task_id": taskID, "mode": "reference", "path": original.path])
        let preview = try command("attachment_cleanup_preview", ["task_id": taskID])
        let attachmentID = try XCTUnwrap(managed["id"] as? String)
        try write { db in
            var row = try router.record(db, attachmentID, type: "attachment")
            row["keep_original"] = true
            try router.save(db, row, type: "attachment")
        }
        let current = try command("task_get", ["task_id": taskID])
        let staleArgs = fields(current).merging(["action":"archive","cleanup":true,
            "cleanup_preview_id":preview["cleanup_preview_id"]!]) { _, new in new }
        // A newly held sole original is allowed to yield an empty cleanup
        // plan in Swift. Use a mismatched nonempty selection for the exact
        // stale-confirmation observation.
        let separate = workspace.appendingPathComponent("second.txt")
        try Data("second!!".utf8).write(to: separate)
        let second = try command("attachment_add", ["task_id": taskID, "mode": "managed_copy", "path": separate.path])
        let stale = try refusal { try command("task_archive", staleArgs) }
        try write { db in
            var row = try router.record(db, attachmentID, type: "attachment")
            row.removeValue(forKey: "keep_original")
            try router.save(db, row, type: "attachment")
            let secondID = try XCTUnwrap(second["id"] as? String)
            var added = try router.record(db, secondID, type: "attachment")
            added["keep_original"] = true
            try router.save(db, added, type: "attachment")
        }
        let fresh = try command("attachment_cleanup_preview", ["task_id": taskID])
        _ = try command("task_archive", fields(current).merging(["action":"archive","cleanup":true,
            "cleanup_preview_id":fresh["cleanup_preview_id"]!]) { _, new in new })
        let list = try command("cleanup_job_list", ["task_id":taskID])
        let job = try XCTUnwrap((list["cleanup_jobs"] as? [JSON])?.first)
        let canceled = try command("cleanup_job_cancel", ["cleanup_job_id":job["id"]!,"expected_revision":job["revision"]!])
        let managedPath = try XCTUnwrap(managed["path"] as? String)
        return [
            "stale": stale, "canceled": canceled["state"] as? String == "canceled",
            "selected_bytes": canceled["selected_logical_original_bytes"]!,
            "original_preserved": FileManager.default.fileExists(atPath: managedPath),
            "external_excluded": (canceled["items"] as? [JSON])?.count == 1
        ]
    }

    func closed() throws -> JSON {
        let samples = try ["aged","recent","old open","old note","pending check"].map(task)
        let ids = try samples.map { try XCTUnwrap($0["id"] as? String) }
        let initial = try projectRecord()
        _ = try command("project_settings_save", ["expected_revision": initial["revision"]!,
            "ticket_cleanup": ["done_evidence_enabled": false, "closed_purge_enabled": true, "closed_days": 3]])
        let past = ISO8601DateFormatter()
        try write { db in
            let statuses = try router.records(db, type: "status", project: project)
            let canceled = try XCTUnwrap(statuses.first { ($0["category"] as? String) == "canceled" }?["id"] as? String)
            for (index, days) in [5,2,20,7,8].enumerated() {
                var row = try router.record(db, ids[index], type: "task")
                let old = past.string(from: Date().addingTimeInterval(Double(-days) * 86_400))
                row["updated_at"] = old
                if index == 2 { row["trashed"] = true; row["archived"] = true }
                else {
                    row["status_id"] = canceled
                    row["closed_at"] = old
                }
                try router.save(db, row, type: "task")
                try db.execute(sql: "UPDATE events SET occurred_at=? WHERE entity_id=?", arguments: [old, ids[index]])
            }
            try router.save(db, ["id":uuid(),"project_id":project,"task_id":ids[4],
                                 "state":"running","revision":1], type:"source_execution")
        }
        _ = try command("message_send", ["task_id":ids[3],"body":"Recent ordinary ticket activity"])
        try router.withTicketCleanupPreparation({ db in
            try router.ticketCleanupSelection(db, project: router.record(db, project, type: "project"))
        }, commit: { db, _, prepared in
            try router.commitTicketLifecycleCleanup(db, prepared: prepared, at: Date())
        })
        return try router.dbQueue.read { db in
            let purged = try ids.map { try router.record(db, $0, type:"task")["purged"] as? Bool == true }
            return ["aged_purged":purged[0],"recent_kept":!purged[1],"open_kept":!purged[2],
                    "note_resets_age":!purged[3],"pending_check_kept":!purged[4]]
        }
    }
}
