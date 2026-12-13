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
        let harness = TriageBulkFixture(conflict: true)
        let fixture = try OwnerFixture { harness.route($0, reply: $1, service: $2) }
        try await fixture.withSession { _ in try await refuseChangedMembership(fixture) }
        let other = Data(#"{"error":{"code":"BULK_CONFLICT","details":{"rows":[{"code":"REVISION_CONFLICT"}]}}}"#.utf8)
        XCTAssertNil(TicketBulkMembershipConflict(rejection: other))
    }

    private func refuseChangedMembership(_ fixture: OwnerFixture) async throws {
        let client = TicketBulkClient(client: fixture.client, project: "p")
        let plan = try triagePlan("add")
        fixture.device.permit()
        let preview = try await client.preview(plan)
        let selected = try plan.restricting(to: preview)
        fixture.device.permit()
        do {
            _ = try await client.apply(selected)
            XCTFail("Expected a membership conflict")
        } catch let conflict as TicketBulkMembershipConflict {
            XCTAssertEqual(conflict.keys, ["P-B"])
            XCTAssertTrue(conflict.detail.hasPrefix("Triage membership changed for P-B. Nothing was changed."))
        }
        let pending = try await client.hasPending()
        XCTAssertFalse(pending)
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

private func triageRow(_ task: String, snapshot: String? = nil, eligible: Bool = true, code: String? = nil,
                       after: Int64? = nil) -> WatchValue {
    var row: [String: WatchValue] = [
        "task_id": .string(task), "key": .string("P-\(task.uppercased())"),
        "current_revision": .integer(4), "eligible": .boolean(eligible),
    ]
    if let snapshot { row["current_membership"] = .string(snapshot) }
    if let code { row["code"] = .string(code) }
    if let after { row["after_revision"] = .integer(after) }
    return .object(row)
}

private func triageResult(_ id: String, rows: [WatchValue], preview: Bool = true) -> WatchValue {
    let affected = Int64(rows.filter { $0["eligible"].bool == true }.count)
    return .object([
        "kind": .string("task_bulk_edit"), "project_id": .string("p"), "command_id": .string(id),
        "rows": .array(rows), "preview": .boolean(preview), "affected_count": .integer(affected),
    ])
}

/// Serves a CL-611 Triage bulk edit: the apply must return every preview snapshot.
private struct TriageBulkFixture: Sendable {
    var conflict = false

    func route(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) -> Bool {
        guard request.method == "POST", request.path == "/v1/commands/task_bulk_edit" else { return false }
        edit(request, reply: reply, service: service)
        return true
    }

    private func edit(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard service.verifiesCommand(request, projectIDInBody: true), let id = request.headers["checklist-command-id"],
              let tasks = request.fields["tasks"] as? [[String: Any]], tasks.count == 2,
              (request.fields["changes"] as? [String: Any])?["kind"] as? String == "triage"
        else { return reply.json(400, ["error": ["code": "INVALID_INPUT"]]) }
        let snapshots = tasks.map { $0["expected_membership"] as? String }
        if request.fields["preview"] as? Bool == true {
            let rows = [triageRow("a", snapshot: "snap-a"), triageRow("b", snapshot: "snap-b")]
            return committed(id, triageResult(id, rows: rows), reply: reply)
        }
        guard snapshots == ["snap-a", "snap-b"] else { return rejected(id, code: "REVISION_REQUIRED", rows: [], reply: reply) }
        if conflict {
            let moved = triageRow("b", snapshot: "moved", eligible: false, code: "MEMBERSHIP_CONFLICT")
            let rows = [triageRow("a", snapshot: "snap-a"), moved]
            return rejected(id, code: "BULK_CONFLICT", rows: rows, reply: reply)
        }
        let rows = [triageRow("a", snapshot: "snap-a", after: 5), triageRow("b", snapshot: "snap-b", after: 5)]
        committed(id, triageResult(id, rows: rows, preview: false), reply: reply)
    }

    private func committed(_ id: String, _ data: WatchValue, reply: LoopbackHTTPS.Reply) {
        reply.json(["command_id": id, "command_outcome": "committed", "data": wire(data)], headers: ["Cache-Control": "no-store"])
    }

    private func rejected(_ id: String, code: String, rows: [WatchValue], reply: LoopbackHTTPS.Reply) {
        let details: [String: Any] = ["rows": rows.map(wire)]
        reply.json(409, ["command_id": id, "command_outcome": "rejected", "error": ["code": code, "details": details]],
                   headers: ["Cache-Control": "no-store"])
    }
}

private func wire(_ value: WatchValue) -> Any {
    (try? JSONSerialization.jsonObject(with: JSONEncoder().encode(value))) ?? [:]
}
