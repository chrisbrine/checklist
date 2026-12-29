import ChecklistTestFixtures
import ChecklistOwner
import ChecklistTransport
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistListOptions
@testable import ChecklistNeedsYou
@testable import ChecklistOverview
@testable import ChecklistProjectSettings
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
@testable import ChecklistGroups

final class GroupActionTests: XCTestCase {
    func testEpicMoveBindsBothEpicsAndTheSelectedTicket() throws {
        let source = try group(.epic, "source", revision: 7)
        let target = try group(.epic, "target", revision: 12)
        let ticket = try self.ticket("ticket", epic: "source", revision: 15)
        let command = try GroupCommand.move(ticket, from: source, to: target)
        XCTAssertEqual(command.method, "group_membership")
        XCTAssertEqual(command.fields, [
            "epic_id": .string("target"), "expected_revision": .integer(12),
            "task_id": .string("ticket"), "expected_task_revision": .integer(15),
            "action": .string("move"), "from_epic_id": .string("source"), "from_epic_revision": .integer(7),
        ])
        XCTAssertEqual(command.revisions, [target.revisionBasis, source.revisionBasis])

        let legacy = try self.ticket("legacy", epic: nil)
        let add = try GroupCommand.move(legacy, from: nil, to: target)
        XCTAssertEqual(add.fields["action"], .string("add"))
        XCTAssertNil(add.fields["from_epic_id"])
    }

    func testEpicMoveRefusesCrossProjectArchivedSameEpicAndUnprovenSource() throws {
        let source = try group(.epic, "source")
        let current = try ticket("ticket", epic: "source")
        let wrongProject = try group(.epic, "target", project: "q")
        let archived = try lifecycleGroup(.epic, "archive", archived: true)
        let target = try group(.epic, "destination")
        XCTAssertThrowsError(try GroupCommand.move(current, from: source, to: wrongProject))
        XCTAssertThrowsError(try GroupCommand.move(current, from: source, to: archived))
        XCTAssertThrowsError(try GroupCommand.move(current, from: source, to: source))
        XCTAssertThrowsError(try GroupCommand.move(current, from: nil, to: target))
    }

    func testTriageMembershipUsesExactMemberWithoutChangingEpic() throws {
        let triage = try group(.triage, "triage", revision: 9, members: ["current"])
        let current = try ticket("current", epic: "kept", revision: 5)
        let other = try ticket("new", epic: "kept", revision: 4)
        let add = try GroupCommand.membership(.add, ticket: other, triage: triage)
        let remove = try GroupCommand.membership(.remove, ticket: current, triage: triage)
        XCTAssertEqual(add.fields, [
            "triage_id": .string("triage"), "task_id": .string("new"), "action": .string("add"),
            "expected_revision": .integer(9), "expected_task_revision": .integer(4),
        ])
        XCTAssertEqual(remove.fields["action"], .string("remove"))
        XCTAssertEqual(remove.fields["expected_task_revision"], .integer(5))
        XCTAssertNil(remove.fields["epic_id"])
        XCTAssertThrowsError(try GroupCommand.membership(.remove, ticket: other, triage: triage))
        XCTAssertThrowsError(try GroupCommand.membership(.add, ticket: current, triage: triage))
    }

    func testAtomicStatusSnapshotRejectsIncompleteDuplicateOrForeignMembers() throws {
        let triage = try group(.triage, "triage", members: ["a", "b"])
        let first = try ticket("a")
        let second = try ticket("b")
        let foreign = try ticket("b", project: "q")
        let unexpected = try ticket("c")
        XCTAssertNoThrow(try TriageStatusSnapshot(triage: triage, tickets: [first, second]))
        XCTAssertThrowsError(try TriageStatusSnapshot(triage: triage, tickets: [first]))
        XCTAssertThrowsError(try TriageStatusSnapshot(triage: triage, tickets: [first, first, second]))
        XCTAssertThrowsError(try TriageStatusSnapshot(triage: triage, tickets: [first, foreign]))
        XCTAssertThrowsError(try TriageStatusSnapshot(triage: triage, tickets: [first, second, unexpected]))
    }

    func testAtomicStatusesUseAllRevisionsAndDoneRequiresDirections() throws {
        let triage = try group(.triage, "triage", revision: 3, members: ["a", "b"])
        let snapshot = try TriageStatusSnapshot(triage: triage, tickets: [
            ticket("a", revision: 19), ticket("b", revision: 27),
        ])
        let parked = try status("parked")
        let transition = try snapshot.command(to: parked, reason: "Changed delivery scope")
        XCTAssertEqual(transition.method, "triage_transition")
        XCTAssertEqual(transition.fields["expected_revision"], .integer(3))
        XCTAssertEqual(transition.fields["expected_member_revisions"], .object(["a": .integer(19), "b": .integer(27)]))
        XCTAssertEqual(transition.fields["target_status_id"], .string("parked-status"))
        XCTAssertNil(transition.fields["expected_direction_cursors"])

        let done = try status("done")
        XCTAssertThrowsError(try snapshot.command(to: done, reason: "Accepted work"))
        let directions: [String: WatchValue] = ["a": .string("direction-a"), "b": .string("direction-b")]
        let complete = try snapshot.command(to: done, reason: "Accepted work", directions: directions)
        XCTAssertEqual(complete.fields["expected_direction_cursors"], .object(directions))
    }

    func testAtomicStatusRefusesByteDistinctIDsThatCannotShareAStringKeyedMap() throws {
        let composed = "caf\u{e9}"
        let decomposed = "cafe\u{301}"
        let triage = try group(.triage, "triage", members: [composed, decomposed])
        let snapshot = try TriageStatusSnapshot(triage: triage, tickets: [ticket(composed), ticket(decomposed)])
        XCTAssertThrowsError(try snapshot.command(to: status("parked"), reason: "Scope changed"))
    }

    func testOnlyExistingTriageOrchestratorCanBeFinishedWithReason() throws {
        let group = try lifecycleGroup(.triage, "triage", orchestrated: true)
        let command = try GroupCommand.finish(group, reason: "The round ended")
        XCTAssertEqual(command.method, "triage_orchestrate")
        XCTAssertEqual(command.fields["action"], .string("finish"))
        XCTAssertEqual(command.fields["reason"], .string("The round ended"))
        XCTAssertThrowsError(try GroupCommand.finish(group, reason: " "))
        XCTAssertThrowsError(try GroupCommand.archive(group))
        let plan = try self.group(.triage, "plan")
        XCTAssertThrowsError(try GroupCommand.finish(plan, reason: "No current session"))
    }

    @MainActor func testMemberReadPagesAcrossVisibilitiesWithoutIndividualTicketReads() async throws {
        let fixture = try WatchFixture { request, reply, _ in Self.memberFixture(request, reply: reply) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }

        let gateway = GroupGateway(client: fixture.client, project: "p")
        let triage = try group(.triage, "triage", members: ["open", "later", "closed", "retained"])
        let rows = try await gateway.memberSummaries(of: triage)
        XCTAssertEqual(Set(rows.map(\.id.id)), ["open", "later", "closed", "retained"])
        let paths = fixture.server.requests.map(\.path)
        XCTAssertFalse(paths.contains { $0.hasPrefix("/v1/projects/p/tickets/") })
        XCTAssertEqual(paths.filter { $0 == "/v1/projects/p/tickets" }.count, 4)
        await fixture.client.close()
    }

    @MainActor func testOverlappingGroupReadsKeepBothReadersCurrent() async throws {
        let held = Record<LoopbackHTTPS.Reply>()
        let fields = Self.groupFields(.epic, "epic")
        let fixture = try WatchFixture { request, reply, _ in
            if request.path == "/v1/projects/p/epics" {
                held.add(reply)
                return true
            }
            return Self.memberFixture(request, reply: reply)
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let first = GroupGateway(client: fixture.client, project: "p")
        let second = GroupGateway(client: fixture.client, project: "p")

        async let left = first.group(.epic, "epic")
        try await waitForWatch { held.values.count == 1 }
        async let right = second.group(.epic, "epic")
        try await waitForWatch { held.values.count == 2 }
        for reply in held.values { reply.json(["data": ["groups": [WatchFixture.dictionary(fields)]]]) }
        let results = try await [left, right]
        XCTAssertEqual(results.map(\.id), [WatchID("p", "epic"), WatchID("p", "epic")])
        await fixture.client.close()
    }

    @MainActor func testLostGroupReceiptUsesOriginalOwnerCommand() async throws {
        let commandID = UUID().uuidString.lowercased()
        let wire = Self.groupFields(.epic, "created")
        let fixture = try WatchFixture { request, reply, service in
            Self.createFixture(request, reply: reply, service: service, commandID: commandID, group: wire)
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let gateway = GroupGateway(client: fixture.client, project: "p")
        let first = GroupMutationState(using: gateway, feature: "scene-create-epic")
        await first.restore()
        fixture.device.permit()
        let sent = await first.submit { try GroupCommand.create(.epic, content: GroupTextDraft(name: "Tools")) }
        XCTAssertNil(sent)
        XCTAssertEqual(first.pendingID, commandID)

        let reopened = GroupMutationState(using: gateway, feature: "scene-create-epic")
        await reopened.restore()
        let result = await reopened.recover(retry: false)
        XCTAssertEqual(result, WatchID("p", "created"))
        XCTAssertNil(reopened.pendingID)
        let requests = fixture.server.requests
        XCTAssertEqual(requests.filter { $0.path == "/v1/commands/epic_create" }.count, 1)
        XCTAssertEqual(requests.filter { $0.path == "/v1/commands/" + commandID }.count, 1)
        await fixture.client.close()
    }

    private func group(_ kind: ChecklistGroupKind, _ id: String, project: String = "p", revision: Int64 = 1,
                       members: [String] = []) throws -> GroupRecord {
        var fields = Self.groupFields(kind, id)
        fields["project_id"] = .string(project)
        fields["revision"] = .integer(revision)
        fields["task_ids"] = .array(members.map(WatchValue.string))
        return try GroupRecord(kind: kind, id: .init(project, id), value: .object(fields))
    }

    private func lifecycleGroup(_ kind: ChecklistGroupKind, _ id: String, archived: Bool = false,
                                orchestrated: Bool = false) throws -> GroupRecord {
        var fields = Self.groupFields(kind, id)
        fields["archived"] = .boolean(archived)
        if orchestrated { fields["orchestration"] = .object(["state": .string("active")]) }
        return try GroupRecord(kind: kind, id: .init("p", id), value: .object(fields))
    }

    private static func groupFields(_ kind: ChecklistGroupKind, _ id: String) -> [String: WatchValue] {
        ["id": .string(id), "project_id": .string("p"), "kind": .string(kind.rawValue),
         "revision": .integer(1), "name": .string(id), "task_ids": .array([])]
    }

    private func ticket(_ id: String, project: String = "p", epic: String? = nil, revision: Int64 = 1) throws -> GroupTicket {
        let fields: [String: WatchValue] = [
            "id": .string(id), "project_id": .string(project), "revision": .integer(revision),
            "epic_id": epic.map(WatchValue.string) ?? .null,
        ]
        return try GroupTicket(id: .init(project, id), value: .object(fields))
    }

    private func status(_ category: String) throws -> TriageStatusChoice {
        try XCTUnwrap(TriageStatusChoice(.object([
            "id": .string(category + "-status"), "name": .string(category), "category": .string(category),
        ])))
    }

    private static func memberFixture(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/projects": WatchFixture.projects(reply)
        case "/v1/tickets": reply.json(WatchFixture.page(tasks: []))
        case "/v1/projects/p/tickets":
            let args = WatchFixture.args(request)
            let view = WatchFixture.view(args)
            let (id, next) = member(for: view["surface"], cursor: args["cursor"])
            let row = WatchFixture.record(id, "p", "queued")
            reply.json(WatchFixture.page(tasks: [row], cursors: .init(next: next)))
        default: return false
        }
        return true
    }

    private static func member(for surface: String?, cursor: String?) -> (String, String?) {
        switch (surface, cursor) {
        case ("tickets", nil): ("open", "more")
        case ("tickets", "more"): ("later", nil)
        case ("archived", _): ("closed", nil)
        default: ("retained", nil)
        }
    }

    private static func createFixture(
        _ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService,
        commandID: String, group: [String: WatchValue]
    ) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/projects/p/settings"): reply.json(["data": ["id": "p", "archived": false]])
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": commandID, "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/epic_create"):
            guard service.verifiesCommand(request, projectIDInBody: true),
                  request.fields["project_id"] as? String == "p",
                  request.fields["name"] as? String == "Tools" else { reply.send(403); return true }
            reply.send(503)
        case ("GET", "/v1/commands/" + commandID):
            reply.json(["command_id": commandID, "command_outcome": "committed",
                        "data": WatchFixture.dictionary(group)])
        default: return false
        }
        return true
    }
}

extension GroupActionTests {
    @MainActor
    func testTriageDoneReadsExactDirectionForEveryCapturedRevision() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            let prefix = "/v1/projects/p/tickets/"
            guard request.path.hasPrefix(prefix), request.path.hasSuffix("/context") else { return false }
            let id = String(request.path.dropFirst(prefix.count).dropLast("/context".count))
            let task = WatchFixture.record(id, "p", "active")
            reply.json(["data": ["project_id": "p", "task": task, "direction_cursor": "proof-" + id]])
            return true
        }
        defer { fixture.server.close() }
        let watch = try await fixture.start(WatchModel())
        defer { watch.cancel() }
        let gateway = GroupGateway(client: fixture.client, project: "p")
        let tickets = try [ticket("one", revision: 4), ticket("two", revision: 4)]
        let cursors = try await gateway.directionCursors(for: tickets)
        XCTAssertEqual(cursors, ["one": .string("proof-one"), "two": .string("proof-two")])
        let triage = try group(.triage, "group", members: ["one", "two"])
        let snapshot = try TriageStatusSnapshot(triage: triage, tickets: tickets)
        let command = try snapshot.command(to: status("done"), reason: "", directions: cursors)
        XCTAssertEqual(command.fields["expected_direction_cursors"], .object(cursors))
        do {
            _ = try await gateway.directionCursors(for: [ticket("one", revision: 3)])
            XCTFail("A cursor for a changed ticket revision may not be used.")
        } catch ClientError.stale {}
        await fixture.client.close()
    }
}
