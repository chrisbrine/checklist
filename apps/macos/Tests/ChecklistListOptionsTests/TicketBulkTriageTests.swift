import ChecklistTestFixtures
@testable import ChecklistListOptions
@testable import ChecklistTransport
import Foundation
import XCTest

@MainActor final class TicketBulkTriageTests: XCTestCase {
    func testTriageApplyReturnsEachPreviewedMembershipSnapshot() throws {
        let plan = try triagePlan("add")
        let rows = [triageRow("a", snapshot: "snap-a"), triageRow("b", snapshot: "snap-b", eligible: false)]
        let preview = try TicketBulkPreview(triageResult("preview", rows: rows), command: "preview", plan: plan)
        XCTAssertNil(sentTasks(plan, preview: true).first?["expected_membership"].string)
        let selected = try plan.restricting(to: preview)
        let sent = sentTasks(selected, preview: false)
        XCTAssertEqual(sent.map { $0["task_id"].string }, ["a"])
        XCTAssertEqual(sent.first?["expected_membership"].string, "snap-a")
        let missing = try TicketBulkPreview(triageResult("preview", rows: [triageRow("a"), triageRow("b")]),
                                            command: "preview", plan: plan)
        XCTAssertThrowsError(try plan.restricting(to: missing))
        let archive = try TicketBulkPlan(project: "p", targets: plan.targets,
                                         change: .edit(.object(["kind": .string("archive"), "action": .string("archive")])))
        let archived = try TicketBulkPreview(triageResult("preview", rows: rows), command: "preview", plan: archive)
        XCTAssertNil(sentTasks(try archive.restricting(to: archived), preview: false).first?["expected_membership"].string)
    }

    func testTriageAddAndRemoveApplyWithTheirPreviewSnapshots() async throws {
        let harness = TriageBulkFixture()
        let fixture = try OwnerFixture { harness.route($0, reply: $1, service: $2) }
        try await fixture.withSession { _ in try await addAndRemove(fixture) }
        XCTAssertEqual(fixture.requests("/v1/commands/task_bulk_edit").count, 4)
    }

    private func addAndRemove(_ fixture: OwnerFixture) async throws {
        let client = TicketBulkClient(client: fixture.client, project: "p")
        for action in ["add", "remove"] {
            let plan = try triagePlan(action)
            fixture.device.permit()
            let preview = try await client.preview(plan)
            XCTAssertEqual(preview.rows.map(\.membership), ["snap-a", "snap-b"])
            fixture.device.permit()
            let receipt = try await client.apply(plan.restricting(to: preview))
            XCTAssertEqual(receipt.targets.map(\.revision), [5, 5])
            XCTAssertEqual(receipt.targets.map(\.membership), [nil, nil])
        }
        let pending = try await client.hasPending()
        XCTAssertFalse(pending)
    }

    func testMembershipChangedAfterPreviewAsksForAFreshPreview() async throws {
        let harness = TriageBulkFixture(outcome: .conflict)
        let fixture = try OwnerFixture { harness.route($0, reply: $1, service: $2) }
        try await fixture.withSession { _ in try await refuseChangedMembership(fixture) }
        let other = Data(#"{"error":{"code":"BULK_CONFLICT","details":{"rows":[{"code":"REVISION_CONFLICT"}]}}}"#.utf8)
        XCTAssertNil(TicketBulkMembershipConflict(rejection: other))
    }

    private func refuseChangedMembership(_ fixture: OwnerFixture) async throws {
        let client = TicketBulkClient(client: fixture.client, project: "p")
        do {
            _ = try await applyPreviewedAdd(client, fixture: fixture)
            XCTFail("Expected a membership conflict")
        } catch let conflict as TicketBulkMembershipConflict {
            assertSelectionChanged(conflict)
        }
        let pending = try await client.hasPending()
        XCTAssertFalse(pending)
    }

    func testRecoveredMembershipConflictAsksForAFreshPreview() async throws {
        let harness = TriageBulkFixture(outcome: .recoveredConflict)
        let fixture = try OwnerFixture { harness.route($0, reply: $1, service: $2) }
        try await fixture.withSession { _ in try await recoverChangedMembership(fixture) }
        XCTAssertEqual(fixture.requests("/v1/commands/task_bulk_edit").count, 3)
    }

    private func recoverChangedMembership(_ fixture: OwnerFixture) async throws {
        let client = TicketBulkClient(client: fixture.client, project: "p")
        do {
            _ = try await applyPreviewedAdd(client, fixture: fixture)
            XCTFail("Expected an unknown outcome")
        } catch ClientError.outcomeUnknown {}
        let found = try await client.pending()
        let saved = try XCTUnwrap(found)
        do {
            _ = try await client.recover(expected: saved.id)
            XCTFail("Expected a recovered membership conflict")
        } catch let conflict as TicketBulkMembershipConflict {
            assertSelectionChanged(conflict)
        }
        let pending = try await client.hasPending()
        XCTAssertFalse(pending)
        // Preview again: the same selection, without the stale snapshots.
        let again = try saved.plan.reselected()
        XCTAssertEqual(sentTasks(again, preview: true).compactMap { $0["expected_membership"].string }, [])
        fixture.device.permit()
        let fresh = try await client.preview(again)
        XCTAssertEqual(fresh.rows.map(\.membership), ["snap-a", "snap-b"])
    }

    private func applyPreviewedAdd(_ client: TicketBulkClient, fixture: OwnerFixture) async throws -> TicketBulkReceipt {
        let plan = try triagePlan("add")
        fixture.device.permit()
        let preview = try await client.preview(plan)
        fixture.device.permit()
        return try await client.apply(plan.restricting(to: preview))
    }

    private func assertSelectionChanged(_ conflict: TicketBulkMembershipConflict) {
        XCTAssertEqual(conflict.keys, ["P-B"])
        XCTAssertTrue(conflict.detail.hasPrefix("Triage membership changed for P-B. Nothing was changed."))
        XCTAssertTrue(conflict.detail.hasSuffix("Preview again to see which tickets are eligible now."))
    }

    private func triagePlan(_ action: String) throws -> TicketBulkPlan {
        let targets = try ["a", "b"].map { try TicketBulkTarget(task: $0, key: "P-\($0.uppercased())", revision: 4) }
        let change: [String: WatchValue] = ["kind": .string("triage"), "triage_id": .string("t1"), "action": .string(action)]
        return try .init(project: "p", targets: targets, change: .edit(.object(change)))
    }

    private func sentTasks(_ plan: TicketBulkPlan, preview: Bool) -> [WatchValue] {
        plan.arguments(preview: preview)["tasks"]?.array ?? []
    }
}

private let membershipReason = "This ticket's Triage membership changed after the preview. Preview again."

private func triageRow(_ task: String, snapshot: String? = nil, eligible: Bool = true, code: String? = nil,
                       after: Int64? = nil) -> WatchValue {
    var row: [String: WatchValue] = [
        "task_id": .string(task), "key": .string("P-\(task.uppercased())"),
        "current_revision": .integer(4), "eligible": .boolean(eligible),
    ]
    if let snapshot { row["current_membership"] = .string(snapshot) }
    if let code { row["code"] = .string(code); row["reason"] = .string(membershipReason) }
    if let after { row.merge(appliedFields(task, after: after)) { _, applied in applied } }
    return .object(row)
}

/// The server's applied-row fields: the new revision, progress fence and before/after values.
private func appliedFields(_ task: String, after: Int64) -> [String: WatchValue] {
    let ticket: (Int64) -> WatchValue = { .object(["id": .string(task), "key": .string("P-\(task.uppercased())"), "revision": .integer($0)]) }
    let member: WatchValue = .object(["id": .string("m-\(task)"), "triage_id": .string("t1"),
                                      "task_id": .string(task), "revision": .integer(1)])
    return ["after_revision": .integer(after), "progress": .string("progress-\(task)"), "before": ticket(4),
            "after": ticket(after), "before_triages": .array([]), "after_triages": .array([member])]
}

private func triageResult(_ id: String, rows: [WatchValue], preview: Bool = true,
                          changes: WatchValue = .object([:])) -> WatchValue {
    let affected = Int64(rows.filter { $0["eligible"].bool == true }.count)
    return .object([
        "kind": .string("task_bulk_edit"), "project_id": .string("p"), "command_id": .string(id),
        "rows": .array(rows), "preview": .boolean(preview), "affected_count": .integer(affected),
        "changes": changes, "files_notice": .string("Unarchiving does not restore cleaned files."),
    ])
}

/// Serves a CL-611 Triage bulk edit with the server's reply shapes (checklist-store-tickets
/// mutations/bulk and the command receipt route): the apply must return every preview snapshot.
private struct TriageBulkFixture: Sendable {
    enum Outcome: Sendable { case apply, conflict, recoveredConflict }
    var outcome = Outcome.apply

    func route(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) -> Bool {
        let receipts = "/v1/commands/"
        if request.method == "GET", outcome == .recoveredConflict, request.path.hasPrefix(receipts) {
            rejectMembership(String(request.path.dropFirst(receipts.count)), reply: reply)
            return true
        }
        guard request.method == "POST", request.path == "/v1/commands/task_bulk_edit" else { return false }
        edit(request, reply: reply, service: service)
        return true
    }

    private func edit(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard service.verifiesCommand(request, projectIDInBody: true), let id = request.headers["checklist-command-id"],
              let tasks = request.fields["tasks"] as? [[String: Any]], tasks.count == 2,
              let changes = request.fields["changes"] as? [String: Any], changes["kind"] as? String == "triage",
              let echoed = try? wire(changes)
        else { return reply.json(400, ["error": ["code": "INVALID_INPUT"]]) }
        if request.fields["preview"] as? Bool == true {
            let rows = [triageRow("a", snapshot: "snap-a"), triageRow("b", snapshot: "snap-b")]
            return succeeded(id, triageResult(id, rows: rows, changes: echoed), reply: reply)
        }
        guard tasks.map({ $0["expected_membership"] as? String }) == ["snap-a", "snap-b"] else {
            return rejected(id, code: "REVISION_REQUIRED", details: snapshotRequired, reply: reply)
        }
        apply(id, changes: echoed, reply: reply)
    }

    private func apply(_ id: String, changes: WatchValue, reply: LoopbackHTTPS.Reply) {
        switch outcome {
        case .apply:
            let rows = [triageRow("a", snapshot: "snap-a", after: 5), triageRow("b", snapshot: "snap-b", after: 5)]
            succeeded(id, triageResult(id, rows: rows, preview: false, changes: changes), reply: reply)
        case .conflict: rejectMembership(id, reply: reply)
        case .recoveredConflict: reply.send(503)
        }
    }

    private var snapshotRequired: [String: Any] {
        ["field": "tasks[].expected_membership",
         "next_step": "Preview first and pass each row's current_membership as expected_membership."]
    }

    private func rejectMembership(_ id: String, reply: LoopbackHTTPS.Reply) {
        let moved = triageRow("b", snapshot: "moved", eligible: false, code: "MEMBERSHIP_CONFLICT")
        let rows = [triageRow("a", snapshot: "snap-a"), moved]
        rejected(id, code: "BULK_CONFLICT", details: ["rows": rows.map(wire), "affected_count": 1], reply: reply)
    }

    private func succeeded(_ id: String, _ data: WatchValue, reply: LoopbackHTTPS.Reply) {
        reply.json(["command_id": id, "command_outcome": "succeeded", "data": wire(data)], headers: ["Cache-Control": "no-store"])
    }

    /// The receipt route's statuses: REVISION_REQUIRED is 428 and other refusals such as BULK_CONFLICT are 409.
    private func rejected(_ id: String, code: String, details: [String: Any], reply: LoopbackHTTPS.Reply) {
        let status = code == "REVISION_REQUIRED" ? 428 : 409
        reply.json(status, ["command_id": id, "command_outcome": "rejected", "error": ["code": code, "details": details]],
                   headers: ["Cache-Control": "no-store"])
    }
}

private func wire(_ value: WatchValue) -> Any {
    (try? JSONSerialization.jsonObject(with: JSONEncoder().encode(value))) ?? [:]
}
