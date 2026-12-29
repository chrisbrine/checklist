import ChecklistTestFixtures
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistFileReferences
@testable import ChecklistGroups
@testable import ChecklistNeedsYou
@testable import ChecklistOverview
@testable import ChecklistProjectSettings
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistWorkReview
@testable import ChecklistWorkspaceWindow
import ChecklistOwner
@testable import ChecklistListOptions
@testable import ChecklistTransport
import ChecklistWatchCore
import Foundation
import XCTest

@MainActor final class ListOptionsTests: XCTestCase {
    func testOwnerListQueryEncodesCompoundFiltersAndClosedSurface() throws {
        var query = WatchQuery(project: "p", epic: "none", actualAssignee: "session-1")
        query.text = "Build"
        query.surface = .canceled
        query.tagIDs = ["accent", "tools"]
        query.tagMode = .none
        query.plannedAssignee = "human"
        query.grouping = .epic
        query.order = .updated
        query.triage = "triage"

        let wire = try query.request(cursor: "next")
        let view = try unpack(wire)["view"]
        XCTAssertEqual(wire.path, ["v1", "projects", "p", "tickets"])
        XCTAssertEqual(wire.arguments.first(where: { $0.name == "cursor" })?.value, "next")
        XCTAssertEqual(view["surface"].string, "archived")
        XCTAssertEqual(view["status_filter"].string, "canceled")
        XCTAssertEqual(view["tag_ids"].array, [.string("accent"), .string("tools")])
        XCTAssertEqual(view["tag_mode"].string, "none")
        XCTAssertEqual(view["planned_assignee"].string, "human")
        XCTAssertEqual(view["actual_assignee"].string, "session-1")
        XCTAssertEqual(view["group_by"].string, "epic")
        XCTAssertEqual(view["order_by"].string, "updated_desc")
        XCTAssertEqual(view["epic_id"].string, "none")
        XCTAssertEqual(view["triage_id"].string, "triage")
        var changed = query
        changed.tagMode = .all
        XCTAssertNotEqual(query, changed)
    }

    func testSelectionDefersSameScopePageAndHidesRevokedRows() throws {
        let p = WatchID("p", "same")
        let q = WatchID("q", "same")
        let another = WatchID("p", "other")
        let old = try ticketPage([p, q, another])
        let newer = try ticketPage([p, another])
        var selection = TicketListSelection()
        selection.begin(on: old)
        selection.toggle(p, extendsRange: false, rows: [p, q, another])
        selection.toggle(another, extendsRange: true, rows: [p, q, another])
        XCTAssertEqual(selection.ids, [p, q, another])
        XCTAssertEqual(selection.heldPage(replacing: newer, projects: ["p".opaqueID, "q".opaqueID])?.readID, old.readID)
        XCTAssertNil(selection.heldPage(replacing: newer, projects: ["p".opaqueID]))
        selection.apply(newer)
        XCTAssertEqual(selection.ids, [p, another])
        XCTAssertNil(selection.heldPage(replacing: newer, projects: ["p".opaqueID]))
    }

    func testRowInteractionDefersReorderingWithoutSelectingTickets() throws {
        let old = try ticketPage([.init("p", "first"), .init("p", "second")])
        let newest = try ticketPage([.init("p", "second"), .init("p", "first")])
        var selection = TicketListSelection()
        selection.holdUpdates(true, on: old)
        selection.observe(newest)
        XCTAssertFalse(selection.active)
        XCTAssertEqual(selection.heldPage(replacing: newest, projects: ["p".opaqueID])?.tasks.first?.id.id, "first")
        selection.holdUpdates(false, on: newest)
        XCTAssertNil(selection.heldPage(replacing: newest, projects: ["p".opaqueID]))
    }

    func testPresetsRestoreFilterValuesWithinTheirOwnProjectOnly() throws {
        var query = WatchQuery(project: "p")
        query.tagIDs = ["tools"]
        query.tagMode = .all
        query.status = "parked"
        query.order = .priority
        var presets = TicketViewPresets()
        for i in 1...11 { presets.add("View \(i)", query: query) }
        XCTAssertEqual(presets.views.count, 10)
        let snapshot = try JSONEncoder().encode(presets)
        let restored = try JSONDecoder().decode(TicketViewPresets.self, from: snapshot)
        XCTAssertEqual(restored.activeView?.query, query)
        XCTAssertNil(WatchQuery(project: "q").restoring(query))
        let reset = query.resetTicketFilters
        XCTAssertEqual(reset.status, "all")
        XCTAssertTrue(reset.tagIDs.isEmpty)
        XCTAssertEqual(reset.order, .priority)
    }

    func testPreviewRequiresExactIdentitiesAndRestrictsExplicitApply() throws {
        let plan = try editPlan()
        let command = "test-command"
        let first = outcome("a", revision: 4)
        let blocked = outcome("b", revision: 6, eligible: false)
        let preview = try TicketBulkPreview(receipt(command, rows: [first, blocked]), command: command, plan: plan)
        let selected = try plan.restricting(to: preview)
        XCTAssertEqual(selected.targets.map(\.task), ["a"])
        XCTAssertEqual(preview.blocked.map(\.key), ["P-B"])
        XCTAssertThrowsError(try TicketBulkPreview(receipt(command, rows: [first, first]), command: command, plan: plan))
        XCTAssertThrowsError(try TicketBulkPreview(receipt(command, rows: [first, outcome("b", revision: 6)]),
                                                   command: command, plan: plan))
        XCTAssertThrowsError(try TicketBulkPreview(receipt(command, rows: [first, outcome("b", revision: 4)], project: "q"),
                                                   command: command, plan: plan))
        let committed = try TicketBulkReceipt(receipt(command, rows: [outcome("a", revision: 4, after: 5)], preview: false),
                                              command: command, plan: selected)
        XCTAssertEqual(committed.targets.first?.revision, 5)
    }

    func testAssignmentReasonAndCancelReasonAreTyped() throws {
        var form = TicketBulkForm()
        form.status = "cancel"
        XCTAssertNil(form.change(sessions: []))
        form.reason = "Cancel in this project"
        guard case .edit(let status)? = form.change(sessions: []) else { return XCTFail("Expected status change") }
        XCTAssertEqual(status["reason"].string, "Cancel in this project")
        form.kind = .assignee
        form.assignee = "human"
        guard case .edit(let assignment)? = form.change(sessions: []) else { return XCTFail("Expected planned assignment") }
        XCTAssertEqual(assignment["planned_assignee"].string, "human")
        XCTAssertEqual(assignment["assignment_reason"].string, form.reason)
    }

    func testArchivedQueuedDraftKeepsItsOwnSection() throws {
        let common: [String: WatchValue] = [
            "project_id": .string("p"), "status_category": .string("queued"), "readiness": .string("draft"),
        ]
        let live = try XCTUnwrap(WatchRow(.object(common.merging(["id": .string("active")]) { _, value in value })))
        let closed = common.merging(["id": .string("closed"), "archived": .boolean(true)]) { _, value in value }
        let archived = try XCTUnwrap(WatchRow(.object(closed)))
        XCTAssertEqual(statusGroups([live, archived]).map(\.title), ["Drafts", "Archived · Draft"])
        XCTAssertTrue(statusGroups([live, archived], activeOnly: true).isEmpty)
    }

    func testStatusGroupsMergeAndSortInterleavedTriageMembersInWorkflowOrder() throws {
        let rows = try [
            statusRow("q2", key: "CL-10", category: "queued", name: "Queued", extra: [
                "priority": .string("low"), "created_at": .string("2026-12-10T10:01:00Z"),
                "updated_at": .string("2026-12-10T10:10:00Z"),
            ]),
            statusRow("a2", key: "CL-12", category: "active", name: "In progress", extra: [
                "priority": .string("normal"), "created_at": .string("2026-12-10T10:02:00Z"),
                "updated_at": .string("2026-12-10T10:09:00Z"),
            ]),
            statusRow("r2", key: "CL-11", category: "review", name: "Review", extra: [
                "priority": .string("urgent"), "created_at": .string("2026-12-10T10:03:00Z"),
                "updated_at": .string("2026-12-10T10:08:00Z"),
            ]),
            statusRow("d1", key: "CL-13", category: "queued", name: "Queued", extra: [
                "readiness": .string("draft"), "created_at": .string("2026-12-10T10:04:00Z"),
                "updated_at": .string("2026-12-10T10:07:00Z"),
            ]),
            statusRow("a1", key: "CL-9", category: "active", name: "Working", extra: [
                "priority": .string("high"), "created_at": .string("2026-12-10T10:00:00Z"),
                "updated_at": .string("2026-12-10T10:06:00Z"),
            ]),
            statusRow("q1", key: "CL-8", category: "queued", name: "Queued", extra: [
                "priority": .string("urgent"), "created_at": .string("2026-12-10T10:00:00Z"),
                "updated_at": .string("2026-12-10T10:05:00Z"),
            ]),
            statusRow("b1", key: "CL-14", category: "blocked", name: "Blocked", extra: [
                "created_at": .string("2026-12-10T10:05:00Z"), "updated_at": .string("2026-12-10T10:04:00Z"),
            ]),
            statusRow("r1", key: "CL-7", category: "review", name: "Review", extra: [
                "priority": .string("normal"), "created_at": .string("2026-12-10T10:01:00Z"),
                "updated_at": .string("2026-12-10T10:03:00Z"),
            ]),
        ]
        let manual = statusGroups(rows, order: .manual)
        XCTAssertEqual(manual.map(\.title), ["Active", "Review", "Queued", "Blocked", "Drafts"])
        XCTAssertEqual(manual.map(\.category), ["active", "review", "queued", "blocked", "draft"])
        XCTAssertEqual(manual[0].rows.map(\.id.id), ["a1", "a2"])
        XCTAssertEqual(manual[1].rows.map(\.id.id), ["r1", "r2"])
        XCTAssertEqual(manual[2].rows.map(\.id.id), ["q1", "q2"])

        let byPriority = statusGroups(rows, order: .priority)
        XCTAssertEqual(byPriority[0].rows.map(\.id.id), ["a1", "a2"])
        XCTAssertEqual(byPriority[1].rows.map(\.id.id), ["r2", "r1"])
        XCTAssertEqual(byPriority[2].rows.map(\.id.id), ["q1", "q2"])

        let byUpdated = statusGroups(rows, order: .updated)
        XCTAssertEqual(byUpdated[0].rows.map(\.id.id), ["a2", "a1"])
        XCTAssertEqual(byUpdated[1].rows.map(\.id.id), ["r2", "r1"])
        XCTAssertEqual(byUpdated[2].rows.map(\.id.id), ["q2", "q1"])
    }

    func testStatusCountsOrderTriageSummaryByWorkflowCategory() throws {
        let triage = try XCTUnwrap(WatchRow(.object(WatchFixture.triage)))
        XCTAssertEqual(statusCountEntries(triage).map(\.category), ["active", "review", "queued"])
        XCTAssertEqual(statusCounts(triage), "In progress 3 · Review 2 · Queued 4")
        XCTAssertEqual(statusCounts(triage, activeOnly: true), "In progress 3")
    }

    func testExpandedTriageMembersMergeInWorkflowOrderBeforeOrdinaryTickets() throws {
        let tasks = [
            WatchFixture.record("queued", "p", "queued"),
            WatchFixture.record("active", "p", "active"),
            WatchFixture.record("review", "p", "review"),
            WatchFixture.record("solo", "p", "active"),
        ]
        let envelope = WatchFixture.page(
            tasks: tasks, triages: [WatchFixture.dictionary(WatchFixture.triage)], ordinary: ["solo"]
        )
        let bytes = try JSONSerialization.data(withJSONObject: envelope)
        let page = try WatchTicketPage(JSONDecoder().decode(WatchValue.self, from: bytes)["data"], project: nil, excluding: [])
        let triage = try XCTUnwrap(page.triages.first)
        let members = statusGroups(page.members(in: triage)).flatMap(\.rows)
        XCTAssertEqual((members + page.ordinary).map(\.id.id), ["active", "review", "queued", "solo"])
    }

    func testUncertainCommitRecoversExactReceiptAndUndoUsesCurrentSummaryRevision() async throws {
        let harness = BulkHTTPFixture()
        let fixture = try WatchFixture(extra: { harness.route($0, reply: $1, service: $2) })
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let client = TicketBulkClient(client: fixture.client, project: "p")
        fixture.device.permit()
        let plan = try editPlan()
        let preview = try await client.preview(plan)
        let subset = try plan.restricting(to: preview)
        fixture.device.permit()
        await verifyPendingApply(subset, client: client, expected: harness.mutationID)
        let pending = try await client.pending()
        XCTAssertEqual(pending?.plan.targets.map(\.task), ["a"])
        XCTAssertEqual(pending?.plan.change.summary, "Archive")
        await verifyWrongRecovery(client)
        let recovered = try await client.recover(expected: harness.mutationID)
        let result = try XCTUnwrap(recovered)
        XCTAssertEqual(result.command, harness.mutationID)
        XCTAssertEqual(result.targets.map(\.task), ["a"])
        let outstanding = try await client.hasPending()
        XCTAssertFalse(outstanding)
        let undo = try await client.undoPlan(result)
        XCTAssertEqual(undo.change, .undo(result.command))
        XCTAssertEqual(undo.targets.map(\.revision), [9])
        let seen = fixture.server.requests
        XCTAssertEqual(seen.filter { $0.path == "/v1/commands/task_bulk_edit" }.count, 2)
        XCTAssertEqual(seen.filter { $0.path == "/v1/projects/p/tickets" }.count, 2)
        XCTAssertFalse(seen.contains { $0.path == "/v1/projects/p/tickets/a" })
        await fixture.client.close()
    }

    private func verifyPendingApply(_ plan: TicketBulkPlan, client: TicketBulkClient, expected: String) async {
        do {
            _ = try await client.apply(plan)
            XCTFail("Expected an unknown outcome")
        } catch ClientError.outcomeUnknown(let id) { XCTAssertEqual(id, expected) }
        catch { XCTFail("Unexpected apply error: \(error)") }
    }

    private func verifyWrongRecovery(_ client: TicketBulkClient) async {
        do {
            _ = try await client.recover(expected: "another-command")
            XCTFail("Expected a stale recovery selection")
        } catch ClientError.stale {
        } catch { XCTFail("Unexpected recovery error: \(error)") }
    }

    private func unpack(_ query: ProjectionQuery) throws -> WatchValue {
        let wire = try XCTUnwrap(query.arguments.first(where: { $0.name == "filter" })?.value)
        let standard = wire.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let padded = standard + String(repeating: "=", count: (4 - standard.count % 4) % 4)
        return try JSONDecoder().decode(WatchValue.self, from: XCTUnwrap(Data(base64Encoded: padded)))
    }

    private func ticketPage(_ ids: [WatchID]) throws -> WatchTicketPage {
        let result = WatchFixture.page(tasks: ids.map { WatchFixture.record($0.id, $0.project, "active") })
        let decoded = try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: result))
        return try WatchTicketPage(decoded["data"], project: nil, excluding: [])
    }

    private func editPlan() throws -> TicketBulkPlan {
        let targets = try ["a", "b"].map { try TicketBulkTarget(task: $0, key: "P-\($0.uppercased())", revision: 4) }
        return try .init(project: "p", targets: targets, change: .edit(.object(["kind": .string("archive"), "action": .string("archive")])))
    }
}

private func statusRow(
    _ id: String, key: String, category: String, name: String, extra: [String: WatchValue] = [:]
) throws -> WatchRow {
    var fields: [String: WatchValue] = [
        "id": .string(id), "project_id": .string("p"), "key": .string(key),
        "status_category": .string(category), "status_name": .string(name),
    ]
    for (field, value) in extra { fields[field] = value }
    return try XCTUnwrap(WatchRow(.object(fields)))
}

private func outcome(_ task: String, revision: Int64, eligible: Bool = true, after: Int64? = nil) -> WatchValue {
    var row: [String: WatchValue] = [
        "task_id": .string(task), "key": .string("P-\(task.uppercased())"),
        "current_revision": .integer(revision), "eligible": .boolean(eligible),
    ]
    if let after { row["after_revision"] = .integer(after) }
    return .object(row)
}

private func receipt(_ id: String, rows: [WatchValue], project: String = "p", preview: Bool = true) -> WatchValue {
    .object([
        "kind": .string("task_bulk_edit"), "project_id": .string(project), "command_id": .string(id),
        "rows": .array(rows), "preview": .boolean(preview), "affected_count": .integer(Int64(rows.filter { $0["eligible"].bool == true }.count)),
    ])
}

private struct BulkHTTPFixture: Sendable {
    let previewID = UUID().uuidString.lowercased()
    let mutationID = UUID().uuidString.lowercased()
    let admissions = Record<Bool>()

    func route(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("POST", "/v1/command-admissions"): admit(reply)
        case ("POST", "/v1/commands/task_bulk_edit"): edit(request, reply: reply, service: service)
        case ("GET", "/v1/commands/" + mutationID):
            reply.json(envelope(mutationID, data: receipt(mutationID, rows: [outcome("a", revision: 4, after: 5)], preview: false)))
        case ("GET", "/v1/projects/p/tickets"): currentSummaries(request, reply: reply)
        default: return false
        }
        return true
    }

    private func admit(_ reply: LoopbackHTTPS.Reply) {
        let index = admissions.add(true)
        let id = index == 1 ? previewID : mutationID
        reply.json(["command_id": id, "command_admission": ScriptedService.randomSecret()],
                   headers: ["Cache-Control": "no-store"])
    }

    private func edit(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard service.verifiesCommand(request, projectIDInBody: true),
              let targets = request.fields["tasks"] as? [[String: Any]], request.fields["project_id"] as? String == "p"
        else { reply.json(403, ["error": ["code": "OWNER_PROOF_REFUSED"]]); return }
        if request.fields["preview"] as? Bool == true, targets.count == 2 {
            let rows = [outcome("a", revision: 4), outcome("b", revision: 5, eligible: false)]
            reply.json(envelope(previewID, data: receipt(previewID, rows: rows)))
        } else if targets.count == 1, targets.first?["task_id"] as? String == "a" {
            reply.send(503)
        } else {
            reply.json(400, ["error": ["code": "INVALID_INPUT"]])
        }
    }

    private func currentSummaries(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) {
        let rows = WatchFixture.args(request)["archived"] == "true" ? [] : [["id": "a", "project_id": "p", "key": "P-A", "revision": 9]]
        reply.json(["data": ["tasks": rows, "total": rows.count, "has_more": false]])
    }

    private func envelope(_ command: String, data: WatchValue) -> [String: Any] {
        ["command_id": command, "command_outcome": "committed", "data": WatchFixture.dictionary(data.fields)]
    }
}
