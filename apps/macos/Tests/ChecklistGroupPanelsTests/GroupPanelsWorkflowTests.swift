import ChecklistGroupPanels
import ChecklistGroups
import ChecklistListOptions
import ChecklistTicketIntents
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

/// Workflow, shared-case parity, atomic Triage status-for-all, orchestration instruction,
/// and 200-ticket resolver proofs for CL-864 T6 (`ChecklistGroupPanels`).
@MainActor
final class GroupPanelsWorkflowTests: XCTestCase {
    func testGroupAndBulkRouteValidationAndBounds() {
        let p = TicketID("p")
        // Valid group routes.
        XCTAssertNotNil(GroupFormRoute.resolve(.init(project: p, group: .epic, groupID: nil, revision: nil, form: .new)))
        XCTAssertNotNil(GroupFormRoute.resolve(.init(project: p, group: .epic, groupID: TicketID("e1"), revision: TicketID("2"), form: .moveIn)))
        XCTAssertNotNil(GroupFormRoute.resolve(.init(project: p, group: .triage, groupID: TicketID("g1"), revision: TicketID("4"), form: .status)))
        XCTAssertNotNil(GroupFormRoute.resolve(.init(project: p, group: .triage, groupID: TicketID("g1"), revision: TicketID("4"), form: .orchestrate)))

        // Invalid group/form pairings and revisions refused.
        XCTAssertNil(GroupFormRoute.resolve(.init(project: p, group: .epic, groupID: TicketID("e1"), revision: TicketID("2"), form: .finish)))
        XCTAssertNil(GroupFormRoute.resolve(.init(project: p, group: .epic, groupID: TicketID("e1"), revision: TicketID("2"), form: .status)))
        XCTAssertNil(GroupFormRoute.resolve(.init(project: p, group: .triage, groupID: TicketID("g1"), revision: TicketID("4"), form: .moveOut)))
        XCTAssertNil(GroupFormRoute.resolve(.init(project: p, group: .epic, groupID: TicketID("e1"), revision: nil, form: .new)))
        XCTAssertNil(GroupFormRoute.resolve(.init(project: p, group: .epic, groupID: TicketID("e1"), revision: TicketID("0"), form: .edit)))

        // Bulk bounds: 1...200 unique single-project targets; empty for undo/recover.
        let one = [DisplayedRevision(project: p, id: TicketID("t1"), revision: TicketID("3"))]
        XCTAssertNotNil(BulkFormRoute.resolve(.init(project: p, change: .status, targets: one)))
        XCTAssertNotNil(BulkFormRoute.resolve(.init(project: p, change: .undo, targets: [])))
        XCTAssertNotNil(BulkFormRoute.resolve(.init(project: p, change: .recover, targets: [])))
        XCTAssertNil(BulkFormRoute.resolve(.init(project: p, change: .undo, targets: one)))
        XCTAssertNil(BulkFormRoute.resolve(.init(project: p, change: .status, targets: [])))
        let crossProject = one + [DisplayedRevision(project: TicketID("other"), id: TicketID("t2"), revision: TicketID("1"))]
        XCTAssertNil(BulkFormRoute.resolve(.init(project: p, change: .status, targets: crossProject)))
        let overLimit = (1...201).map { DisplayedRevision(project: p, id: TicketID("t\($0)"), revision: TicketID("1")) }
        XCTAssertNil(BulkFormRoute.resolve(.init(project: p, change: .status, targets: overLimit)))
    }

    private func groupCases() throws -> WatchValue {
        let casesURL = URL(filePath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/group-cases.json")
        let data = try Data(contentsOf: casesURL)
        return try JSONDecoder().decode(WatchValue.self, from: data)
    }

    func testSharedGroupCasesMatchExactNativeSignedCommands() throws {
        let root = try groupCases()
        for entry in root["group_cases"].array {
            let built = try buildGroupCommand(from: entry)
            XCTAssertEqual(built.method, entry["method"].string, entry["name"].string ?? "")
            XCTAssertEqual(WatchValue.object(built.fields), entry["fields"], entry["name"].string ?? "")
        }
        for entry in root["bulk_cases"].array {
            let change = try buildBulkChange(from: entry)
            XCTAssertEqual(change.method, entry["method"].string, entry["name"].string ?? "")
            guard case .edit(let fields) = change else { return XCTFail("Expected edit change") }
            XCTAssertEqual(fields, entry["changes"], entry["name"].string ?? "")
        }
    }

    func testAtomicTriageStatusForAllBuildsExpectedRevisionsAndHandlesBlockedRefusal() async throws {
        let fixture = try OwnerFixture { request, reply, service in
            if request.method == "POST", request.path == "/v1/commands/triage_transition" {
                guard service.verifiesCommand(request, projectIDInBody: true),
                      let id = request.headers["checklist-command-id"] else { return false }
                reply.json(409, ["command_id": id, "command_outcome": "rejected",
                                 "error": ["code": "TRIAGE_TRANSITION_BLOCKED"]],
                           headers: ["Cache-Control": "no-store"])
                return true
            }
            return false
        }
        let triage = try makeTriageRecord(id: "g1", revision: 4, taskIDs: ["t1", "t2"], orchestrated: false)
        let tickets = try [
            makeGroupTicket(id: "t1", key: "CL-1", revision: 5),
            makeGroupTicket(id: "t2", key: "CL-2", revision: 6),
        ]
        let snapshot = try TriageStatusSnapshot(triage: triage, tickets: tickets)
        let queued = try XCTUnwrap(TriageStatusChoice(try wire(["id": "st-q", "name": "Queued", "category": "queued"])))
        let done = try XCTUnwrap(TriageStatusChoice(try wire(["id": "st-d", "name": "Done", "category": "done"])))

        let queuedCmd = try snapshot.command(to: queued, reason: "Batch queue")
        XCTAssertEqual(queuedCmd.method, "triage_transition")
        XCTAssertEqual(queuedCmd.fields["expected_member_revisions"], .object(["t1": .integer(5), "t2": .integer(6)]))

        // Done requires direction cursors for every member.
        XCTAssertThrowsError(try snapshot.command(to: done, reason: ""))
        let doneCmd = try snapshot.command(to: done, reason: "", directions: ["t1": .string("dir-1"), "t2": .string("dir-2")])
        XCTAssertEqual(doneCmd.fields["expected_direction_cursors"], .object(["t1": .string("dir-1"), "t2": .string("dir-2")]))

        // Missing member fails snapshot creation (all-or-none).
        XCTAssertThrowsError(try TriageStatusSnapshot(triage: triage, tickets: [tickets[0]]))

        // Blocked refusal leaves all members unchanged and reports exact plain-English message.
        try await fixture.withSession { scope in
            let action = try OwnerAction(queuedCmd.method, project: "p", subject: queuedCmd.target.subject, fields: queuedCmd.fields) {}
            fixture.device.permit()
            do {
                _ = try await action.send(using: fixture.client, scope: scope)
                XCTFail("Expected TRIAGE_TRANSITION_BLOCKED")
            } catch {
                XCTAssertEqual(
                    GroupOperationError.message(error),
                    "The server blocked at least one ticket. The Triage status stayed the same."
                )
            }
        }
    }

    func testTriageOrchestrationInstructionAndGroupRecordLoaderEnforceExactRevision() async throws {
        let signatures = Record<Int>()
        let fixture = try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, _ in
            if request.path == "/v1/projects/p/triages" {
                OwnerFixture.respond(reply, data: ["groups": [Self.planTriageDict(revision: 4)]])
                return true
            }
            return false
        }
        try await fixture.withSession { scope in
            let gateway = GroupGateway(client: fixture.client, project: "p")
            // Stale revision refused cleanly.
            do {
                _ = try await GroupRecordLoader.load(gateway: gateway, kind: .triage, id: "g1", expectedRevision: 3, action: .edit)
                XCTFail("Expected stale revision error")
            } catch ClientError.stale {}

            let fresh = try await GroupRecordLoader.load(gateway: gateway, kind: .triage, id: "g1", expectedRevision: 4, action: .orchestrate)
            let req = try TriageNativeRequest(fresh, action: .start)
            let instruction = try await req.prepare(using: gateway, scope: scope, text: "Start Pass 42")
            let text = try XCTUnwrap(instruction)
            XCTAssertTrue(text.contains("triage_orchestrate"))
            XCTAssertTrue(text.contains("\"expected_revision\":4"))
            XCTAssertTrue(text.contains("\"triage_id\":\"g1\""))
            XCTAssertEqual(signatures.values.count, 0, "Preparing orchestration instruction must never sign")
        }
    }

    func testBulkTargetResolverChunksTwoHundredTicketsReadOnlyAndChecksUndoReceipt() async throws {
        let signatures = Record<Int>()
        let deltaCalls = Record<Int>()
        let fixture = try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, _ in
            if request.path == "/v1/projects/p/settings" {
                OwnerFixture.respond(reply, data: ["id": "p", "name": "Checklist", "archived": false])
                return true
            }
            if request.path == "/v1/projects/p/tickets" {
                let ids = (Self.queryParam("ids", in: request) ?? "").split(separator: ",").map(String.init)
                deltaCalls.add(ids.count)
                let tasks: [[String: Any]] = ids.map { id in
                    ["id": id, "project_id": "p", "key": "CL-\(id.dropFirst(2))", "revision": 7]
                }
                OwnerFixture.respond(reply, data: ["tasks": tasks, "has_more": false])
                return true
            }
            return false
        }
        try await fixture.withSession { _ in
            let targets = (1...200).map { BulkFormRoute.CheckedTarget(id: "t-\($0)", revision: 7) }
            let route = BulkFormRoute(project: "p", kind: .edit(.status, targets))
            let loaded = try await BulkTargetResolver.prepare(client: fixture.client, route: route)
            XCTAssertEqual(loaded.projectName, "Checklist")
            XCTAssertEqual(loaded.initialKind, .status)
            XCTAssertEqual(loaded.mode.targets.count, 200)
            XCTAssertEqual(loaded.mode.targets.first?.key, "CL-1")
            XCTAssertEqual(loaded.mode.targets.last?.key, "CL-200")
            XCTAssertEqual(deltaCalls.values, [50, 50, 50, 50])
            XCTAssertEqual(signatures.values.count, 0, "Target resolution must never sign")

            // Undo with no saved receipt fails with plain-English message.
            do {
                _ = try await BulkTargetResolver.prepare(client: fixture.client, route: BulkFormRoute(project: "p", kind: .undo))
                XCTFail("Expected noPreviousReceipt")
            } catch {
                XCTAssertEqual(BulkTargetResolver.message(error), "There is no recent bulk change to undo in this project.")
            }
        }
    }

    private func buildGroupCommand(from entry: WatchValue) throws -> GroupCommand {
        let kind: ChecklistGroupKind = entry["kind"].string == "epic" ? .epic : .triage
        switch entry["operation"].string {
        case "create":
            let draft = GroupTextDraft(name: entry["draft"]["name"].string ?? "", brief: entry["draft"]["brief"].string ?? "")
            return try GroupCommand.create(kind, content: draft)
        case "edit":
            let rec = try makeGroupRecord(kind: kind, id: entry["group_id"].string ?? "", revision: entry["revision"].integer ?? 1)
            let draft = GroupTextDraft(name: entry["draft"]["name"].string ?? "", brief: entry["draft"]["brief"].string ?? "", basedOnRevision: rec.revision)
            return try GroupCommand.edit(rec, content: draft)
        case "archive":
            let rec = try makeGroupRecord(kind: kind, id: entry["group_id"].string ?? "", revision: entry["revision"].integer ?? 1)
            return try GroupCommand.archive(rec)
        case "move":
            let from = try makeGroupRecord(kind: .epic, id: entry["from_epic_id"].string ?? "", revision: entry["from_epic_revision"].integer ?? 1)
            let to = try makeGroupRecord(kind: .epic, id: entry["to_epic_id"].string ?? "", revision: entry["to_epic_revision"].integer ?? 1)
            let ticket = try makeGroupTicket(id: entry["task_id"].string ?? "", key: "CL-1", revision: entry["task_revision"].integer ?? 1, epic: from.id.id)
            return try GroupCommand.move(ticket, from: from, to: to)
        default:
            return try buildTriageGroupCommand(from: entry)
        }
    }

    private func buildTriageGroupCommand(from entry: WatchValue) throws -> GroupCommand {
        let id = entry["group_id"].string ?? "", rev = entry["revision"].integer ?? 1
        switch entry["operation"].string {
        case "membership_add":
            let triage = try makeTriageRecord(id: id, revision: rev, taskIDs: [], orchestrated: false)
            let ticket = try makeGroupTicket(id: entry["task_id"].string ?? "", key: "CL-9", revision: entry["task_revision"].integer ?? 1)
            return try GroupCommand.membership(.add, ticket: ticket, triage: triage)
        case "membership_remove":
            let taskID = entry["task_id"].string ?? ""
            let triage = try makeTriageRecord(id: id, revision: rev, taskIDs: [taskID], orchestrated: false)
            let ticket = try makeGroupTicket(id: taskID, key: "CL-1", revision: entry["task_revision"].integer ?? 1)
            return try GroupCommand.membership(.remove, ticket: ticket, triage: triage)
        case "status_all":
            let revMap = entry["expected_member_revisions"].fields
            let ids = revMap.keys.sorted()
            let triage = try makeTriageRecord(id: id, revision: rev, taskIDs: ids, orchestrated: false)
            let tickets = try ids.map { try makeGroupTicket(id: $0, key: "CL-\($0)", revision: revMap[$0]?.integer ?? 1) }
            let choice = try XCTUnwrap(TriageStatusChoice(try wire(["id": entry["target_status_id"].string ?? "", "name": "Queued", "category": "queued"])))
            return try TriageStatusSnapshot(triage: triage, tickets: tickets).command(to: choice, reason: entry["reason"].string ?? "")
        default:
            let triage = try makeTriageRecord(id: id, revision: rev, taskIDs: [], orchestrated: true)
            return try GroupCommand.finish(triage, reason: entry["reason"].string ?? "")
        }
    }

    private func buildBulkChange(from entry: WatchValue) throws -> TicketBulkChange {
        var form = TicketBulkForm()
        switch entry["form_kind"].string {
        case "status":
            form.kind = .status
            form.status = entry["status"].string ?? "queue"
            form.reason = entry["reason"].string ?? ""
        case "tags":
            form.kind = .tags
            form.tags = Set(entry["tags"].array.compactMap { $0.string?.opaqueID })
            form.removingTags = entry["removing_tags"].bool == true
        case "assignee":
            form.kind = .assignee
            form.assignee = entry["assignee"].string ?? "unassigned"
        case "epic":
            form.kind = .epic
            form.group = entry["group"].string ?? ""
        case "triage":
            form.kind = .triage
            form.group = entry["group"].string ?? ""
            form.triageAction = entry["triage_action"].string ?? "add"
        default:
            form.kind = .archive
            form.archiveAction = entry["archive_action"].string ?? "archive"
        }
        return try XCTUnwrap(form.change(sessions: []))
    }

    private func makeGroupRecord(kind: ChecklistGroupKind, id: String, revision: Int64) throws -> GroupRecord {
        if kind == .triage { return try makeTriageRecord(id: id, revision: revision, taskIDs: [], orchestrated: false) }
        let val = try wire(["id": id, "project_id": "p", "kind": "epic", "name": "Epic", "archived": false, "revision": revision, "task_ids": []])
        return try GroupRecord(kind: .epic, id: WatchID("p", id), value: val)
    }

    private func makeTriageRecord(id: String, revision: Int64, taskIDs: [String], orchestrated: Bool) throws -> GroupRecord {
        let orch: [String: Any] = orchestrated ? ["state": "active"] : ["state": "plan"]
        let val = try wire(["id": id, "project_id": "p", "kind": "triage", "name": "Triage", "archived": false,
                            "revision": revision, "task_ids": taskIDs, "orchestration": orch])
        return try GroupRecord(kind: .triage, id: WatchID("p", id), value: val)
    }

    private func makeGroupTicket(id: String, key: String, revision: Int64, epic: String? = nil) throws -> GroupTicket {
        var dict: [String: Any] = ["id": id, "project_id": "p", "key": key, "title": "Title", "revision": revision]
        if let epic { dict["epic_id"] = epic }
        return try GroupTicket(id: WatchID("p", id), value: try wire(dict))
    }

    nonisolated private static func planTriageDict(revision: Int) -> [String: Any] {
        ["id": "g1", "project_id": "p", "kind": "triage", "key": "CL-T1", "name": "Pass 42",
         "purpose": "Plan", "archived": false, "revision": revision, "plan": true,
         "orchestrator": NSNull(), "task_ids": []]
    }

    nonisolated private static func queryParam(_ name: String, in request: LoopbackHTTPS.Request) -> String? {
        guard let query = request.query, !query.isEmpty,
              let components = URLComponents(string: "https://example.invalid?\(query)") else { return nil }
        return components.queryItems?.first { $0.name == name }?.value
    }
}

extension GroupPanelsWorkflowTests {
    /// Repeat each prepared native command at the journal boundary, including bulk Apply and Undo.
    func testRepeatedGroupAndBulkCommandsKeepOneSignedRequest() async throws {
        let held = HeldReplies()
        let fixture = try OwnerFixture { request, reply, service in
            guard request.method == "POST", request.path.hasPrefix("/v1/commands/") else { return false }
            held.answer {
                OwnerFixture.accept(request, using: service, reply, data: ["recorded": true])
            }
            return true
        }
        try await fixture.withSession { scope in
            let cases = try groupCases()
            for entry in try cases.requireArray("group_cases") {
                let command = try buildGroupCommand(from: entry)
                let action = try OwnerAction(command.method, project: "p", subject: command.target.subject, fields: command.fields) {}
                try await checkRepeated(action, method: command.method, fixture: fixture, scope: scope, held: held)
            }
            let target = try TicketBulkTarget(task: "task-1", key: "CL-1", revision: 5)
            var changes = try cases.requireArray("bulk_cases").map { try buildBulkChange(from: $0) }
            changes.append(.undo(UUID().uuidString))
            for change in changes {
                let plan = try TicketBulkPlan(project: "p", targets: [target], change: change)
                let action = try plan.action(preview: false)
                try await checkRepeated(action, method: change.method, fixture: fixture, scope: scope, held: held)
            }
        }
    }

    private func checkRepeated(
        _ action: OwnerAction, method: String, fixture: OwnerFixture, scope: InstallationScope, held: HeldReplies
    ) async throws {
        let path = "/v1/commands/" + method
        let admissions = fixture.requests("/v1/command-admissions").count
        let requests = fixture.requests(path).count
        fixture.device.permit()
        let first = try await held.whileHeld({ try await action.send(using: fixture.client, scope: scope) }) {
            let request = try XCTUnwrap(fixture.requests(path).last)
            let id = try XCTUnwrap(request.headers["checklist-command-id"])
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pending, [id], method)
            let repeated = try await action.send(using: fixture.client, scope: scope)
            XCTAssertEqual(repeated, .pending(id), method)
        }
        guard case .committed(let id, _) = first else { return XCTFail("No receipt for \(method)") }
        XCTAssertEqual(fixture.requests(path).last?.headers["checklist-command-id"], id)
        XCTAssertEqual(fixture.requests(path).count, requests + 1, method)
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissions + 1, method)
    }
}
