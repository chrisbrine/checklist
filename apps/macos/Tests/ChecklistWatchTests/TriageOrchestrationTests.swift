import ChecklistTestFixtures
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistTrustedControls
@testable import ChecklistWatchCore
@testable import ChecklistWorkReview
@testable import ChecklistWorkspaceWindow
@testable import ChecklistGroups

@MainActor
final class TriageOrchestrationTests: XCTestCase {
    func testScopedProjectionPreparesEachNativeActionWithoutPostingAsOwner() async throws {
        let projection = Record<FixtureRow>()
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/projects/p/triages", WatchFixture.args(request)["triage_id"] == "triage",
                  let row = projection.values.last else { return false }
            reply.json(row.wire)
            return true
        }
        defer { fixture.server.close() }
        let watch = try await fixture.start(WatchModel())
        defer { watch.cancel() }
        let gateway = GroupGateway(client: fixture.client, project: "p")
        let scope = try await fixture.client.currentProjectScope("p")
        let cases: [ActionCase] = [
            .init(connection: nil, action: .start, prompt: "eligible enrolled Codex, Claude or Gemini conversation"),
            .init(connection: "current", action: .checkpoint, prompt: "exact current claude session \"holder\" at authorization generation 3"),
            .init(connection: "recovery_required", action: .resume, prompt: "same verified native conversation as claude session \"holder\""),
            .init(connection: "current", action: .takeover, prompt: "different eligible enrolled Codex, Claude or Gemini conversation than claude session \"holder\""),
        ]
        for test in cases {
            let row = FixtureRow(connection: test.connection)
            try await verify(test, row: row, gateway: gateway, scope: scope, projection: projection)
        }
        let requests = fixture.server.requests
        XCTAssertEqual(requests.filter { $0.path == "/v1/projects/p/triages" }.count, 4)
        XCTAssertFalse(requests.contains { $0.path == "/v1/commands/triage_orchestrate" })
        await fixture.client.close()
    }

    func testPreparationDistinguishesMissingRefusedAndStaleBindings() async throws {
        let modes = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/projects/p/triages" else { return false }
            Self.reply(reply, mode: modes.values.last)
            return true
        }
        defer { fixture.server.close() }
        let watch = try await fixture.start(WatchModel())
        defer { watch.cancel() }
        let gateway = GroupGateway(client: fixture.client, project: "p")
        let scope = try await fixture.client.currentProjectScope("p")
        let request = try TriageNativeRequest(FixtureRow(connection: "current").record, action: .checkpoint)
        for mode in ["404", "501"] {
            modes.add(mode)
            let instruction = try await request.prepare(using: gateway, scope: scope, text: "")
            XCTAssertNil(instruction)
        }
        for mode in ["generation", "connection", "revision", "wrongID"] {
            modes.add(mode)
            do {
                _ = try await request.prepare(using: gateway, scope: scope, text: "")
                XCTFail("Accepted \(mode)")
            } catch ClientError.stale {} catch ClientError.invalidResponse where mode == "wrongID" {}
        }
        try await verifyRefusal(request, gateway: gateway, scope: scope, modes: modes)
        let mismatchedGateway = GroupGateway(client: fixture.client, project: "other-project")
        do {
            _ = try await request.prepare(using: mismatchedGateway, scope: scope, text: "")
            XCTFail("Accepted mismatched project gateway")
        } catch ClientError.stale {}
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/projects/p/triages" }.count, 7)
        await fixture.client.close()
    }

    func testOnlyProjectedActionsAndValidReasonsCanBePrepared() throws {
        let plan = try FixtureRow(connection: nil).record
        let recovery = try FixtureRow(connection: "recovery_required").record
        let current = try FixtureRow(connection: "current").record
        XCTAssertThrowsError(try TriageNativeRequest(plan, action: .takeover))
        XCTAssertThrowsError(try TriageNativeRequest(current, action: .start))
        XCTAssertThrowsError(try TriageNativeRequest(current, action: .resume))
        XCTAssertThrowsError(try TriageNativeRequest(recovery, action: .checkpoint))
        XCTAssertThrowsError(try TriageNativeRequest(recovery, action: .resume).arguments(" \n"))
        XCTAssertThrowsError(try TriageNativeRequest(current, action: .takeover).arguments(String(repeating: "😀", count: 1001)))
        let archived = try FixtureRow(connection: nil, archived: true).record
        XCTAssertThrowsError(try TriageNativeRequest(archived, action: .start))
    }

    func testAtomicDoneRefusalKeepsAllCurrentMembersAndDoesNotRetry() async throws {
        let command = UUID().uuidString.lowercased()
        let group = FixtureRow(connection: nil, members: ["first", "second"])
        let fixture = try WatchFixture { request, reply, service in
            Self.refuseAtomicTransition(request, reply: reply, service: service, command: command, group: group)
        }
        defer { fixture.server.close() }
        let watch = try await fixture.start(WatchModel())
        defer { watch.cancel() }
        let gateway = GroupGateway(client: fixture.client, project: "p")
        let state = GroupMutationState(using: gateway, feature: "atomic-direction-refusal")
        let tickets = try [Self.ticket("first", revision: 3), Self.ticket("second", revision: 4)]
        let choice = try XCTUnwrap(TriageStatusChoice(.object([
            "id": .string("custom-done"), "name": .string("Released"), "category": .string("done"),
        ])))
        let snapshot = try TriageStatusSnapshot(triage: group.record, tickets: tickets)
        await state.restore()
        fixture.device.permit()
        let result = await state.submit {
            try snapshot.command(to: choice, reason: "Release", directions: ["first": .string("first-proof"), "second": .string("second-proof")])
        }
        XCTAssertNil(result)
        XCTAssertNil(state.pendingID)
        XCTAssertEqual(state.issue, "The server blocked at least one ticket. The Triage status stayed the same.")
        let fresh = try await gateway.group(.triage, "triage")
        XCTAssertEqual(try fresh.orderedMemberIDs(), ["first".opaqueID, "second".opaqueID])
        let requests = fixture.server.requests
        XCTAssertEqual(requests.filter { $0.path == "/v1/commands/triage_transition" }.count, 1)
        XCTAssertFalse(requests.contains { $0.path == "/v1/commands/task_transition" })
        await fixture.client.close()
    }

    private func verify(_ test: ActionCase, row: FixtureRow, gateway: GroupGateway, scope: InstallationScope,
                        projection: Record<FixtureRow>) async throws {
        projection.add(row)
        let request = try TriageNativeRequest(row.record, action: test.action)
        let prepared = try await request.prepare(using: gateway, scope: scope, text: "  Continue safely  ")
        let instruction = try XCTUnwrap(prepared)
        XCTAssertTrue(instruction.contains(test.prompt))
        XCTAssertTrue(instruction.contains("Omit `command_id` on a fresh MCP write"))
        XCTAssertTrue(instruction.contains("command_status"))
        XCTAssertTrue(instruction.contains("identical arguments"))
        XCTAssertTrue(instruction.contains("work_claim"))
        XCTAssertFalse(instruction.contains("fresh UUID"))
        let selectors = try XCTUnwrap(instruction.split(separator: "\n").last)
        let arguments = try JSONDecoder().decode([String: WatchValue].self, from: Data(selectors.utf8))
        XCTAssertNil(arguments["command_id"])
        let textKey = test.action.requiresReason ? "reason" : "progress"
        XCTAssertEqual(arguments, ["project_id": .string("p"), "triage_id": .string("triage"),
                                   "expected_revision": .integer(12), "action": .string(test.action.rawValue),
                                   textKey: .string("Continue safely")])
    }

    private func verifyRefusal(_ request: TriageNativeRequest, gateway: GroupGateway, scope: InstallationScope,
                               modes: Record<String>) async throws {
        modes.add("403")
        do {
            _ = try await request.prepare(using: gateway, scope: scope, text: "")
            XCTFail("Access refusal must stay visible.")
        } catch ClientError.refused(403, "SCOPE_DENIED") {} catch ClientError.revoked {}
    }

    nonisolated private static func reply(_ reply: LoopbackHTTPS.Reply, mode: String?) {
        switch mode {
        case "404": reply.send(404)
        case "501": reply.send(501)
        case "403": reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
        case "generation": reply.json(FixtureRow(connection: "current", generation: "4").wire)
        case "connection": reply.json(FixtureRow(connection: "recovery_required").wire)
        case "revision": reply.json(FixtureRow(connection: "current", revision: 13).wire)
        default: reply.json(FixtureRow(connection: "current", id: "other").wire)
        }
    }

    nonisolated private static func refuseAtomicTransition(
        _ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService, command: String, group: FixtureRow
    ) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects/p/triages"): reply.json(group.wire)
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": command, "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/triage_transition"):
            guard service.verifiesCommand(request, projectIDInBody: true),
                  request.fields["triage_id"] as? String == "triage",
                  request.fields["target_status_id"] as? String == "custom-done",
                  request.fields["expected_revision"] as? Int == 12,
                  request.fields["expected_member_revisions"] as? [String: Int] == ["first": 3, "second": 4],
                  request.fields["expected_direction_cursors"] as? [String: String] == ["first": "first-proof", "second": "second-proof"]
            else { reply.send(400); return true }
            reply.json(409, ["command_id": command, "command_outcome": "rejected",
                             "error": ["code": "TRIAGE_TRANSITION_BLOCKED", "details": [
                                 "blockers": [["task_id": "second", "code": "USER_DIRECTION_PENDING"]],
                             ]]])
        default: return false
        }
        return true
    }

    private static func ticket(_ id: String, revision: Int64) throws -> GroupTicket {
        try GroupTicket(id: .init("p", id), value: .object(["id": .string(id), "project_id": .string("p"), "revision": .integer(revision)]))
    }
}

private struct ActionCase {
    let connection: String?
    let action: TriageNativeAction
    let prompt: String
}

private struct FixtureRow: Sendable {
    let connection: String?
    var generation = "3"
    var revision: Int64 = 12
    var id = "triage"
    var archived = false
    var members: [String] = []

    private var fields: [String: WatchValue] {
        var fields: [String: WatchValue] = ["id": .string(id), "name": .string("Release pass"), "project_id": .string("p"),
                                            "kind": .string("triage"), "revision": .integer(revision), "archived": .boolean(archived),
                                            "plan": .boolean(connection == nil), "orchestrator": .null,
                                            "task_ids": .array(members.map(WatchValue.string))]
        if let connection {
            fields["orchestrator"] = .object(["session_id": .string("holder"), "orchestration_id": .string("run"),
                                               "provider": .string("claude")])
            fields["orchestration"] = .object(["id": .string("run"), "session_id": .string("holder"),
                                                "state": .string("active"), "provider": .string("claude"),
                                                "session_authorization_generation": .string(generation)])
            fields["orchestration_connection"] = .string(connection)
        }
        return fields
    }

    var wire: [String: Any] { ["data": ["groups": [WatchFixture.dictionary(fields)]]] }
    var record: GroupRecord { get throws { try GroupRecord(kind: .triage, id: .init("p", id), value: .object(fields)) } }
}
