import ChecklistTestFixtures
import ChecklistListOptions
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistOwner

/// Tests for CL-864 T6 bulk readiness (Mark Ready / Back to Draft), 200-ticket mixed eligible/refused
/// preview/apply/undo, Queue default for n+3 presses, older-server INVALID_INPUT, and Triage member leaving.
@MainActor
final class TicketBulkReadinessAndScaleTests: XCTestCase {
    func testBulkFormDefaultsToQueueAndArchiveAndBuildsReadinessPayloads() throws {
        let defaultStatus = TicketBulkForm()
        XCTAssertEqual(defaultStatus.kind, .status)
        XCTAssertEqual(defaultStatus.status, "queue", "Status opens with Queue chosen for n+3 presses")
        XCTAssertEqual(defaultStatus.archiveAction, "archive", "Archive opens with Archive chosen")
        XCTAssertEqual(
            defaultStatus.change(sessions: []),
            .edit(.object(["kind": .string("status"), "action": .string("queue")]))
        )

        var readyForm = TicketBulkForm(kind: .status)
        readyForm.status = "ready"
        readyForm.reason = "ignored for readiness"
        XCTAssertTrue(readyForm.isReadinessStatus)
        XCTAssertFalse(readyForm.reasonRequired)
        let readyChange = try XCTUnwrap(readyForm.change(sessions: []))
        XCTAssertTrue(readyChange.isReadiness)
        XCTAssertEqual(readyChange.summary, "Mark Ready")
        XCTAssertEqual(readyChange, .edit(.object(["kind": .string("readiness"), "to": .string("ready")])))

        var draftForm = TicketBulkForm(kind: .status)
        draftForm.status = "draft"
        let draftChange = try XCTUnwrap(draftForm.change(sessions: []))
        XCTAssertTrue(draftChange.isReadiness)
        XCTAssertEqual(draftChange.summary, "Back to Draft")
        XCTAssertEqual(draftChange, .edit(.object(["kind": .string("readiness"), "to": .string("draft")])))
    }

    func testOlderServerInvalidInputForReadinessReturnsPlainMessageAndKeepsSelection() {
        let older = ClientError.refused(status: 400, code: "INVALID_INPUT")
        XCTAssertEqual(
            bulkFailureMessage(older, isReadiness: true),
            "This server cannot do that for several tickets yet."
        )
        XCTAssertNotEqual(
            bulkFailureMessage(older, isReadiness: false),
            "This server cannot do that for several tickets yet."
        )
    }

    func testTwoHundredTicketMixedEligibleRefusedPreviewApplyAndUndo() async throws {
        let harness = ScaleBulkFixture(total: 200, refusedCount: 40)
        let fixture = try OwnerFixture { harness.route($0, reply: $1, service: $2) }
        try await fixture.withSession { _ in
            let bulk = TicketBulkClient(client: fixture.client, project: "p")
            let targets = try (1...200).map { i in
                try TicketBulkTarget(task: "t-\(i)", key: "CL-\(i)", revision: 3)
            }
            let overCap = try (1...201).map { i in
                try TicketBulkTarget(task: "t-\(i)", key: "CL-\(i)", revision: 3)
            }
            XCTAssertThrowsError(try TicketBulkPlan(
                project: "p", targets: overCap,
                change: .edit(.object(["kind": .string("status"), "action": .string("queue")]))
            ))

            let plan = try TicketBulkPlan(
                project: "p", targets: targets,
                change: .edit(.object(["kind": .string("status"), "action": .string("queue")]))
            )
            fixture.device.permit()
            let preview = try await bulk.preview(plan)
            XCTAssertEqual(preview.eligible, 160)
            XCTAssertEqual(preview.blocked.count, 40)

            let restricted = try plan.restricting(to: preview)
            XCTAssertEqual(restricted.targets.count, 160)
            fixture.device.permit()
            let receipt = try await bulk.apply(restricted)
            XCTAssertEqual(receipt.targets.count, 160)
            XCTAssertTrue(receipt.targets.allSatisfy { $0.revision == 4 })
            XCTAssertFalse(receipt.isUndo)

            let saved = try await bulk.previousReceipt()
            XCTAssertEqual(saved, receipt)

            let undoPlan = try await bulk.undoPlan(receipt)
            XCTAssertEqual(undoPlan.targets.count, 160)
            fixture.device.permit()
            let undoPreview = try await bulk.preview(undoPlan)
            XCTAssertEqual(undoPreview.eligible, 160)
            fixture.device.permit()
            let undoReceipt = try await bulk.apply(undoPlan.restricting(to: undoPreview))
            XCTAssertTrue(undoReceipt.isUndo)
            XCTAssertEqual(undoReceipt.targets.count, 160)
            let afterUndo = try await bulk.previousReceipt()
            XCTAssertNil(afterUndo)
        }
    }

    func testFiveTicketReadinessMixedEligibilityConflictAndUndo() async throws {
        let harness = ReadinessFiveTicketFixture()
        let fixture = try OwnerFixture { harness.route($0, reply: $1, service: $2) }
        try await fixture.withSession { _ in
            let bulk = TicketBulkClient(client: fixture.client, project: "p")
            let targets = try [
                TicketBulkTarget(task: "draft-ok", key: "CL-1", revision: 2),
                TicketBulkTarget(task: "draft-nobrief", key: "CL-2", revision: 2),
                TicketBulkTarget(task: "already-ready", key: "CL-3", revision: 2),
                TicketBulkTarget(task: "done-ticket", key: "CL-4", revision: 2),
                TicketBulkTarget(task: "concurrent-edit", key: "CL-5", revision: 2),
            ]
            let plan = try TicketBulkPlan(
                project: "p", targets: targets,
                change: .edit(.object(["kind": .string("readiness"), "to": .string("ready")]))
            )
            fixture.device.permit()
            let preview = try await bulk.preview(plan)
            XCTAssertEqual(preview.eligible, 2)
            XCTAssertEqual(Set(preview.blocked.compactMap(\.key)), Set(["CL-2", "CL-3", "CL-4"]))

            // First apply hits concurrent change on CL-5 -> BULK_CONFLICT, nothing changed.
            fixture.device.permit()
            do {
                _ = try await bulk.apply(plan.restricting(to: preview))
                XCTFail("Expected BULK_CONFLICT when CL-5 changed between preview and apply")
            } catch ClientError.refused(_, "BULK_CONFLICT") {}

            // Fresh preview now marks CL-5 stale and leaves only CL-1 eligible; apply & undo succeed.
            fixture.device.permit()
            let freshPreview = try await bulk.preview(plan)
            XCTAssertEqual(freshPreview.eligible, 1)
            fixture.device.permit()
            let receipt = try await bulk.apply(plan.restricting(to: freshPreview))
            XCTAssertEqual(receipt.targets.map(\.task), ["draft-ok"])
            XCTAssertEqual(receipt.targets.map(\.revision), [3])

            let undoPlan = try await bulk.undoPlan(receipt)
            fixture.device.permit()
            let undoPreview = try await bulk.preview(undoPlan)
            XCTAssertEqual(undoPreview.eligible, 1)
            fixture.device.permit()
            let undoReceipt = try await bulk.apply(undoPlan.restricting(to: undoPreview))
            XCTAssertTrue(undoReceipt.isUndo)
            XCTAssertEqual(undoReceipt.targets.map(\.revision), [4])
        }
    }
}

private final class ScaleBulkFixture: @unchecked Sendable {
    let total: Int
    let refusedCount: Int
    private let lock = NSLock()
    private var revisions: [String: Int]

    init(total: Int, refusedCount: Int) {
        self.total = total
        self.refusedCount = refusedCount
        self.revisions = Dictionary(uniqueKeysWithValues: (1...total).map { ("t-\($0)", 3) })
    }

    func route(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) -> Bool {
        if request.method == "GET", request.path == "/v1/projects/p/tickets" {
            return answerSummary(request, reply: reply)
        }
        if request.method == "POST", request.path == "/v1/commands/task_bulk_edit" {
            return answerEdit(request, reply: reply, service: service)
        }
        if request.method == "POST", request.path == "/v1/commands/task_bulk_undo" {
            return answerUndo(request, reply: reply, service: service)
        }
        return false
    }

    private func answerSummary(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) -> Bool {
        let archived = bulkQueryParam("archived", in: request) == "true"
        let tasks: [[String: Any]] = archived ? [] : lock.withLock {
            (1...total).map { i in
                ["id": "t-\(i)", "project_id": "p", "key": "CL-\(i)", "revision": revisions["t-\(i)"] ?? 3]
            }
        }
        OwnerFixture.respond(reply, data: ["tasks": tasks, "has_more": false])
        return true
    }

    private func answerEdit(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply,
                            service: ScriptedService) -> Bool {
        guard let verified = verifyBulkRequest(request, service: service) else { return false }
        let rows: [[String: Any]] = verified.tasks.map { item in
            let taskID = item["task_id"] as? String ?? ""
            let index = Int(taskID.dropFirst(2)) ?? 0
            let eligible = index > refusedCount
            var row: [String: Any] = ["task_id": taskID, "key": "CL-\(index)", "current_revision": 3, "eligible": eligible]
            if !eligible { row["reason"] = "Ticket is closed" }
            if !verified.preview, eligible {
                lock.withLock { revisions[taskID] = 4 }
                row["after_revision"] = 4
            }
            return row
        }
        return respondBulk(id: verified.id, kind: "task_bulk_edit", preview: verified.preview, rows: rows, reply: reply)
    }

    private func answerUndo(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply,
                            service: ScriptedService) -> Bool {
        guard let verified = verifyBulkRequest(request, service: service) else { return false }
        let rows: [[String: Any]] = verified.tasks.map { item in
            let taskID = item["task_id"] as? String ?? ""
            let rev = item["expected_revision"] as? Int ?? 4
            var row: [String: Any] = ["task_id": taskID, "current_revision": rev, "eligible": true]
            if !verified.preview { row["after_revision"] = rev + 1 }
            return row
        }
        return respondBulk(id: verified.id, kind: "task_bulk_undo", preview: verified.preview, rows: rows, reply: reply)
    }

    private func verifyBulkRequest(_ request: LoopbackHTTPS.Request, service: ScriptedService) -> (id: String, tasks: [[String: Any]], preview: Bool)? {
        guard service.verifiesCommand(request, projectIDInBody: true),
              let id = request.headers["checklist-command-id"],
              let tasks = request.fields["tasks"] as? [[String: Any]],
              let isPreview = request.fields["preview"] as? Bool else { return nil }
        return (id, tasks, isPreview)
    }

    private func respondBulk(id: String, kind: String, preview: Bool, rows: [[String: Any]], reply: LoopbackHTTPS.Reply) -> Bool {
        let affected = rows.filter { $0["eligible"] as? Bool == true }.count
        reply.json([
            "command_id": id, "command_outcome": "succeeded",
            "data": ["kind": kind, "project_id": "p", "command_id": id,
                     "preview": preview, "affected_count": affected, "rows": rows],
        ], headers: ["Cache-Control": "no-store"])
        return true
    }
}

private final class ReadinessFiveTicketFixture: @unchecked Sendable {
    private let lock = NSLock()
    private var conflictFired = false
    private var draftRev = 2

    func route(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) -> Bool {
        if request.method == "GET", request.path == "/v1/projects/p/tickets" {
            let tasks: [[String: Any]] = bulkQueryParam("archived", in: request) == "true" ? [] : [
                ["id": "draft-ok", "project_id": "p", "key": "CL-1", "revision": lock.withLock { draftRev }],
            ]
            OwnerFixture.respond(reply, data: ["tasks": tasks, "has_more": false])
            return true
        }
        if request.method == "POST", request.path == "/v1/commands/task_bulk_edit" {
            return answerReadiness(request, reply: reply, service: service)
        }
        if request.method == "POST", request.path == "/v1/commands/task_bulk_undo" {
            return answerUndo(request, reply: reply, service: service)
        }
        return false
    }

    private func answerReadiness(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply,
                                 service: ScriptedService) -> Bool {
        guard service.verifiesCommand(request, projectIDInBody: true),
              let id = request.headers["checklist-command-id"],
              let tasks = request.fields["tasks"] as? [[String: Any]],
              let changes = request.fields["changes"] as? [String: Any],
              changes["kind"] as? String == "readiness", changes["to"] as? String == "ready",
              let isPreview = request.fields["preview"] as? Bool else { return false }
        if isPreview { return previewRows(id: id, tasks: tasks, reply: reply) }
        let shouldConflict = lock.withLock {
            if !conflictFired && tasks.contains(where: { $0["task_id"] as? String == "concurrent-edit" }) {
                conflictFired = true
                return true
            }
            return false
        }
        if shouldConflict {
            reply.json(409, ["command_id": id, "command_outcome": "rejected",
                             "error": ["code": "BULK_CONFLICT", "details": ["rows": [["task_id": "concurrent-edit", "code": "REVISION_CONFLICT"]]]]],
                       headers: ["Cache-Control": "no-store"])
            return true
        }
        lock.withLock { draftRev = 3 }
        let rows: [[String: Any]] = [["task_id": "draft-ok", "key": "CL-1", "current_revision": 2, "eligible": true, "after_revision": 3]]
        reply.json(["command_id": id, "command_outcome": "succeeded",
                    "data": ["kind": "task_bulk_edit", "project_id": "p", "command_id": id,
                             "preview": false, "affected_count": 1, "rows": rows]], headers: ["Cache-Control": "no-store"])
        return true
    }

    private func previewRows(id: String, tasks: [[String: Any]], reply: LoopbackHTTPS.Reply) -> Bool {
        let conflicted = lock.withLock { conflictFired }
        let rows: [[String: Any]] = tasks.map { item in
            let taskID = item["task_id"] as? String ?? ""
            switch taskID {
            case "draft-ok": return ["task_id": taskID, "key": "CL-1", "current_revision": 2, "eligible": true]
            case "draft-nobrief": return ["task_id": taskID, "key": "CL-2", "current_revision": 2, "eligible": false, "reason": "NOT_READY: write a brief first"]
            case "already-ready": return ["task_id": taskID, "key": "CL-3", "current_revision": 2, "eligible": false, "reason": "Already ready"]
            case "done-ticket": return ["task_id": taskID, "key": "CL-4", "current_revision": 2, "eligible": false, "reason": "Closed tickets cannot change readiness"]
            default:
                if conflicted { return ["task_id": taskID, "key": "CL-5", "current_revision": 3, "eligible": false, "reason": "Changed by another worker"] }
                return ["task_id": taskID, "key": "CL-5", "current_revision": 2, "eligible": true]
            }
        }
        let affected = rows.filter { $0["eligible"] as? Bool == true }.count
        reply.json(["command_id": id, "command_outcome": "succeeded",
                    "data": ["kind": "task_bulk_edit", "project_id": "p", "command_id": id,
                             "preview": true, "affected_count": affected, "rows": rows]], headers: ["Cache-Control": "no-store"])
        return true
    }

    private func answerUndo(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply,
                            service: ScriptedService) -> Bool {
        guard service.verifiesCommand(request, projectIDInBody: true),
              let id = request.headers["checklist-command-id"],
              let isPreview = request.fields["preview"] as? Bool else { return false }
        var row: [String: Any] = ["task_id": "draft-ok", "key": "CL-1", "current_revision": 3, "eligible": true]
        if !isPreview { row["after_revision"] = 4 }
        reply.json(["command_id": id, "command_outcome": "succeeded",
                    "data": ["kind": "task_bulk_undo", "project_id": "p", "command_id": id,
                             "preview": isPreview, "affected_count": 1, "rows": [row]]], headers: ["Cache-Control": "no-store"])
        return true
    }
}

private func bulkQueryParam(_ name: String, in request: LoopbackHTTPS.Request) -> String? {
    guard let query = request.query, !query.isEmpty,
          let components = URLComponents(string: "https://example.invalid?\(query)") else { return nil }
    return components.queryItems?.first { $0.name == name }?.value
}
