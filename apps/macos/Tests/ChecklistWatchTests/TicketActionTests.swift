import ChecklistTestFixtures
import ChecklistOwner
import ChecklistWatchCore
@testable import ChecklistTicketActions
import ChecklistTransport
import Foundation
import XCTest

final class TicketActionTests: XCTestCase {
    private static let id = WatchID("p", "task")

    func testEditPatchPreservesAcceptanceIdentifiersAndUntouchedFields() throws {
        let criterion: WatchValue = .object(["id": .string("keep-id"), "text": .string("Existing")])
        let target = Self.target(fields: ["acceptance": .array([criterion]), "tag_ids": .array([.string("retired")])])
        var draft = try TicketEditDraft(target)
        draft.content.acceptance[0].text = "Changed wording"
        draft.content.tags.append("new")
        let command = try draft.command()
        XCTAssertEqual(command.arguments["expected_revision"], .integer(4))
        XCTAssertEqual(command.arguments["patch"]?["acceptance"].array.first?["id"], .string("keep-id"))
        XCTAssertEqual(command.arguments["patch"]?["tag_ids"], .array([.string("retired"), .string("new")]))
        XCTAssertNil(command.arguments["patch"]?.fields["brief"])
        XCTAssertEqual(command.basis, .tags(["new"]))
    }

    func testDraftRebaseKeepsAnotherUsersUntouchedFields() throws {
        var draft = try TicketEditDraft(Self.target())
        draft.content.title = "Local title"
        let changed = Self.target(fields: ["revision": .integer(5), "brief": .string("Changed brief")])
        let reviewed = try draft.rebased(on: changed)
        XCTAssertEqual(reviewed.content.brief, "Changed brief")
        XCTAssertEqual(reviewed.content.title, "Local title")
        XCTAssertEqual(try reviewed.command().arguments["expected_revision"], .integer(5))
        XCTAssertEqual(reviewed.patch, ["title": .string("Local title")])
    }

    func testStatusOnlyDisplaysGuardedOwnerTargetsAndRequiresTerminalReasons() throws {
        let review = try status("review")
        XCTAssertFalse(TicketTransition.selected(review).allowed(Self.target()))
        XCTAssertThrowsError(try TicketTransition.cancel.command(for: Self.target(), reason: "  "))
        let cancel = try TicketTransition.cancel.command(for: Self.target(), reason: "Stopped work")
        XCTAssertEqual(cancel.arguments["action"], .string("cancel"))
        let closed = Self.target(fields: ["status_category": .string("done")])
        let queued = try status("queued")
        XCTAssertThrowsError(try TicketTransition.selected(queued).command(for: closed, reason: ""))
        let reopen = try TicketTransition.selected(queued).command(for: closed, reason: "New evidence")
        XCTAssertEqual(reopen.arguments["action"], .string("reopen"))
        XCTAssertEqual(reopen.arguments["target_status_id"], .string("queued"))
    }

    func testStatusUndoUsesCurrentResultRevisionAndAnAllowedPreviousStatus() throws {
        let target = Self.target(fields: ["status_id": .string("queued-one")])
        let transition = try TicketTransition.cancel.command(for: target, reason: "Stopped work")
        let record: WatchValue = .object([
            "id": .string("task"), "project_id": .string("p"), "revision": .integer(12), "status_id": .string("canceled"),
        ])
        guard case let .changed(undo?, _) = try transition.result(record) else { return XCTFail("Missing status Undo") }
        XCTAssertEqual(undo.arguments["expected_revision"], .integer(12))
        XCTAssertEqual(undo.arguments["target_status_id"], .string("queued-one"))
        XCTAssertNil(undo.arguments["action"])
        XCTAssertEqual(undo.basis, .status("queued-one", category: "queued"))
        let protected = Self.target(fields: ["status_id": .string("active"), "status_category": .string("active")])
        XCTAssertNil(TicketStatusUndo(protected))
    }

    func testAssignmentUsesCurrentRolePolicyAndExactWorkerGeneration() throws {
        let policy: WatchValue = .object([
            "revision": .integer(3), "policy": .object([
                "allowed_providers": .array([.string("codex"), .string("claude")]),
                "roles": .object(["implementer": .object(["providers": .array([.string("codex")])])]),
            ]),
        ])
        let candidates = [worker("good"), worker("ended", state: "ended"), worker("other", project: "q"),
                          worker("other-provider", provider: "claude")]
        let workers = try TicketWorkers(policy: policy, sessions: .object(["sessions": .array(candidates)]), project: "p")
        XCTAssertEqual(workers.rows.map(\.selector), ["good"])
        let eligible = try XCTUnwrap(workers.rows.first)
        var draft = try TicketAssignmentDraft(Self.target(), choice: .worker(eligible, policy: workers.policy))
        XCTAssertThrowsError(try draft.command())
        draft.reason = "Assign the existing worker"
        let command = try draft.command()
        XCTAssertEqual(command.basis, .worker(eligible, policy: 3))
        XCTAssertEqual(command.arguments["patch"]?["planned_assignee"]["session_id"], .string("good"))
    }

    func testArchivePreviewBindsProjectTicketAndRevision() throws {
        let revision = try XCTUnwrap(Self.target().revision)
        let value: [String: WatchValue] = [
            "project_id": .string("p"), "task_id": .string("task"), "task_revision": .integer(4),
            "cleanup_preview_id": .string(UUID().uuidString), "clean_bytes": .integer(150),
            "retained_bytes": .integer(400), "held_bytes": .integer(10),
        ]
        let preview = try TicketArchivePreview(.object(value), revision: revision)
        XCTAssertEqual(try preview.confirmation(clean: true).arguments["cleanup_preview_id"], value["cleanup_preview_id"])
        let stale = value.merging(["task_revision": .integer(3)]) { _, proposed in proposed }
        XCTAssertThrowsError(try TicketArchivePreview(.object(stale), revision: revision))
        let wrongProject = value.merging(["project_id": .string("q")]) { _, proposed in proposed }
        XCTAssertThrowsError(try TicketArchivePreview(.object(wrongProject), revision: revision))
    }

    func testRelationUsesExactSourceAndDistinctDependencyModes() throws {
        let target = Self.target(fields: ["disposition": .string("superseded"), "canonical_task_id": .string("other")])
        let correct = WatchID("p", "other")
        XCTAssertEqual(target.canonical, correct)
        XCTAssertThrowsError(try TicketRelationKind.dependency.link(from: target, to: .init("q", "other"), required: true))
        XCTAssertThrowsError(try TicketRelationKind.dependency.link(from: target, to: target.id, required: true))
        let ordered = try TicketRelationKind.dependency.link(from: target, to: correct, required: false)
        let required = try TicketRelationKind.dependency.link(from: target, to: correct, required: true)
        XCTAssertEqual(ordered.arguments["required"], .boolean(false))
        XCTAssertEqual(required.arguments["required"], .boolean(true))
        let row: WatchValue = .object([
            "id": .string("edge"), "project_id": .string("p"), "relation": .string("related_to"),
            "source_task_id": .string("other"), "target_task_id": .string("task"),
        ])
        let relation = try XCTUnwrap(TicketRelation(row, visible: target.id))
        XCTAssertThrowsError(try relation.removal(source: XCTUnwrap(target.revision)))
        let exact = try TicketRevision(id: correct, record: .object([
            "project_id": .string("p"), "id": .string("other"), "revision": .integer(6),
        ]))
        let removal = try relation.removal(source: exact)
        XCTAssertEqual(removal.arguments["task_id"], .string("other"))
        XCTAssertEqual(removal.arguments["expected_revision"], .integer(6))
    }

    @MainActor func testLostEditReplyRecoversOriginalCommandAfterRevisionAdvance() async throws {
        let fake = TicketMutationFixture()
        let fixture = try WatchFixture { fake.respond($0, $1, $2) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }

        let channel = TicketActionChannel(client: fixture.client, screen: Self.id, active: { true })
        var draft = try TicketEditDraft(Self.target())
        draft.content.title = "Edited title"
        try await channel.saveDraft(draft, form: .edit)
        fixture.device.permit()
        let sent = try await channel.send(draft.command())
        XCTAssertEqual(sent, .pending(fake.commandID))
        let active = try await channel.pending()
        let saved = try XCTUnwrap(active)
        XCTAssertEqual(saved.command.revision.version, 4)
        let result = try await channel.send(saved.command, retryID: saved.id)
        guard case let .committed(id, value) = result else { return XCTFail("Expected a recovered committed edit") }
        _ = try await channel.finish(id, command: saved.command, result: value)

        let remaining = try await channel.pending()
        let removed = try await channel.readDraft(TicketEditDraft.self, form: .edit)
        XCTAssertNil(remaining)
        XCTAssertNil(removed)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/commands/task_edit" }.count, 1)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/command-admissions" }.count, 1)
        await fixture.client.close()
    }

    @MainActor func testStaleRevisionRejectsBeforeCommandAdmission() async throws {
        let fake = TicketMutationFixture(alreadyChanged: true)
        let fixture = try WatchFixture { fake.respond($0, $1, $2) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }

        let channel = TicketActionChannel(client: fixture.client, screen: Self.id, active: { true })
        var draft = try TicketEditDraft(Self.target())
        draft.content.title = "Edited title"
        do {
            _ = try await channel.send(draft.command())
            XCTFail("A stale ticket admitted an edit")
        } catch TicketActionIssue.stale {
            XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/command-admissions" }.count, 0)
        }
        await fixture.client.close()
    }

    private static func target(fields: [String: WatchValue] = [:]) -> TicketActionTarget {
        let base: [String: WatchValue] = [
            "id": .string("task"), "project_id": .string("p"), "revision": .integer(4), "status_category": .string("queued"),
            "title": .string("Ticket title"), "brief": .string("Expected outcome"), "readiness": .string("draft"),
        ]
        return .init(id: id, record: .object(base.merging(fields) { _, adopted in adopted }))
    }

    private func status(_ category: String) throws -> TicketChoice {
        try XCTUnwrap(TicketChoice(.object([
            "project_id": .string("p"), "id": .string(category), "name": .string(category), "category": .string(category),
        ]), project: "p"))
    }

    private func worker(_ id: String, project: String = "p", state: String = "active",
                        provider: String = "codex") -> WatchValue {
        .object(["id": .string(id), "project_id": .string(project), "state": .string(state),
                 "provider": .string(provider), "authorization_generation": .string("3")])
    }
}

private final class TicketMutationFixture: @unchecked Sendable {
    let commandID = UUID().uuidString.lowercased()
    private let committed = Record<Bool>()

    init(alreadyChanged: Bool = false) {
        if alreadyChanged { committed.add(true) }
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/projects/p/tickets/task"): reply.json(["data": record])
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": commandID, "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/task_edit"):
            guard service.verifiesCommand(request, projectIDInBody: true),
                  request.fields["task_id"] as? String == "task", request.fields["expected_revision"] as? Int == 4
            else { reply.send(403); return true }
            committed.add(true)
            reply.send(503)
        case ("GET", "/v1/commands/" + commandID):
            reply.json(["command_id": commandID, "command_outcome": "committed", "data": record])
        default: return false
        }
        return true
    }

    private var record: [String: Any] {
        let revision = committed.values.isEmpty ? 4 : 5
        return ["id": "task", "project_id": "p", "revision": revision, "title": "Ticket title"]
    }
}
