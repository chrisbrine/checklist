import ChecklistTestFixtures
import ChecklistOwner
@testable import ChecklistCapture
@testable import ChecklistTransport
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistOverview
@testable import ChecklistProjectSettings
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
final class TicketCaptureTests: XCTestCase {
    @MainActor func testCaptureInputsQueuedDuringDrainDoNotStageAgainAfterReconnect() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            if request.path == "/v1/projects" { WatchFixture.projects(reply); return true }
            if request.path == "/v1/tickets" { reply.json(WatchFixture.page(tasks: [])); return true }
            return false
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let staging = CaptureStaging(directory: directory.appending(path: "staged"))
        let first = try captureInput("first.txt", directory: directory)
        let second = try captureInput("second.txt", directory: directory)
        let editor = CaptureEditor(client: fixture.client, draftID: "host-replay", staging: staging)
        await editor.restore(initialProject: "p")
        let receiver = CaptureInputReceiver(inputs: [first])
        var acknowledged: [UUID] = []
        await receiver.drain(using: editor) { id in
            acknowledged.append(id)
            if id == first.id {
                XCTAssertTrue(receiver.draining)
                receiver.inputs.append(second)
            }
        }
        let staged = editor.draft.files ?? []
        XCTAssertEqual(acknowledged, [first.id, second.id])
        XCTAssertEqual(staged.map(\.name), ["first.txt", "second.txt"])
        stream.cancel()
        await fixture.client.close()

        let replacement = fixture.server.client(storage: fixture.vault, device: fixture.device)
        let resumed = try await startReplacement(replacement, using: fixture.device)
        defer { resumed.cancel() }
        let reloaded = CaptureEditor(client: replacement, draftID: "host-replay", staging: staging)
        await reloaded.restore(initialProject: "p")
        let replay = CaptureInputReceiver(inputs: [first, second])
        await replay.drain(using: reloaded) { acknowledged.append($0) }
        XCTAssertEqual(acknowledged, [first.id, second.id, first.id, second.id])
        XCTAssertEqual(reloaded.draft.files, staged)
        await replacement.close()
    }

    @MainActor func testUnloadedCaptureCannotFlushQueuedInputsOnQuit() async throws {
        let fixture = try WatchFixture()
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        try await fixture.client.saveDraft(Data("invalid capture draft".utf8), target: TicketCapture.storage)
        let editor = CaptureEditor(client: fixture.client, draftID: nil)
        await editor.restore(initialProject: "p")
        XCTAssertFalse(editor.loaded)
        let queued = await editor.flushPresentedInputs(waiting: true, draining: false)
        let empty = await editor.flushPresentedInputs(waiting: false, draining: false)
        XCTAssertFalse(queued)
        XCTAssertTrue(empty)
    }

    private func captureInput(_ name: String, directory: URL) throws -> CaptureInput {
        let file = directory.appending(path: name)
        try Data(name.utf8).write(to: file)
        return CaptureInput(files: [file])
    }

    @MainActor func testReconnectRecoversExactCaptureWithoutSubmittingAgain() async throws {
        let command = UUID().uuidString.lowercased()
        let fixture = try WatchFixture { request, reply, service in
            Self.respond(request, reply: reply, service: service, command: command)
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let draft = TicketCapture(project: "p", epic: "epic", title: "Draft to reconnect", pending: true)
        try await draft.save(using: fixture.client)
        fixture.device.permit()
        let first = try await draft.submit(using: fixture.client)
        XCTAssertEqual(first, .pending(command))
        stream.cancel()
        await fixture.client.close()

        let replacement = fixture.server.client(storage: fixture.vault, device: fixture.device)
        let resumed = try await startReplacement(replacement, using: fixture.device)
        defer { resumed.cancel() }
        let restored = try await TicketCapture.restore(using: replacement)
        XCTAssertEqual(restored, draft)
        let result = try await XCTUnwrap(restored).submit(using: replacement)
        guard case .committed(let id, let value) = result else { return XCTFail("Expected committed capture") }
        XCTAssertEqual(id, command)
        XCTAssertEqual(try draft.createdTicket(value), WatchID("p", "new-ticket"))
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/commands/task_create" }.count, 1)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/command-admissions" }.count, 1)
        await replacement.close()
    }

    func testCaptureRejectsArchivedOrCrossProjectEpicAndMismatchedReceipt() throws {
        let draft = TicketCapture(project: "p", epic: "same", title: "Capture")
        XCTAssertFalse(draft.matchesEpic(.object(["id": .string("same"), "archived": .boolean(true)])))
        XCTAssertFalse(draft.matchesEpic(.object([
            "id": .string("same"), "project_id": .string("q"), "archived": .boolean(false),
        ])))
        XCTAssertThrowsError(try draft.createdTicket(.object([
            "id": .string("created"), "project_id": .string("p"), "epic_id": .string("other"),
        ])))
    }

    func testLegacyPendingDraftKeepsOriginalCommandArguments() throws {
        let old = """
        {"identity":"C0299E8A-B2ED-495A-8DC3-01CB1CB66E2A","project":"p","epic":"e",
         "title":"Pending draft","brief":"Old journal","pending":true}
        """
        let retained = try JSONDecoder().decode(TicketCapture.self, from: Data(old.utf8))
        XCTAssertTrue(retained.pending)
        XCTAssertNil(retained.created)
        XCTAssertNil(retained.files)
        XCTAssertEqual(try retained.commandFields(), [
            "title": .string("Pending draft"), "brief": .string("Old journal"), "epic_id": .string("e"),
        ])
    }

    func testProjectDefaultsAndStructuredStarterArguments() throws {
        let defaults = CaptureDefaults(.object([
            "enabled_kinds": .array([.string("work"), .string("bug")]),
            "default_kind": .string("bug"),
            "starter_overrides": .array([.object(["kind": .string("bug"), "brief_hint": .string("Attach logs")])]),
        ]))
        XCTAssertEqual(defaults.kinds, [.work, .bug])
        XCTAssertEqual(defaults.initialKind, .bug)
        XCTAssertEqual(defaults.hint(for: .bug), "Attach logs")
        let draft = TicketCapture(project: "p", epic: "e", title: "Bug", kind: defaults.initialKind,
                                  starterFields: ["reproduction": "Launch", "expected": "   ", "clip": "Not a Bug field"])
        XCTAssertEqual(try draft.commandFields()["starter_fields"], .object(["reproduction": .string("Launch")]))
        XCTAssertThrowsError(try CaptureKind.bug.parameters(["actual": String(repeating: "ä", count: 2_001)]))
        XCTAssertEqual(try CaptureKind.playtest.parameters(["platform": "macOS", "reproduction": "Wrong kind"]),
                       ["platform": "macOS"])
    }

    @MainActor private func startReplacement(_ client: ChecklistClient, using device: SoftwareDevice) async throws
        -> Task<Void, any Error>
    {
        _ = try await client.probe()
        device.permit()
        try await client.refresh()
        let status = Record<StreamStatus>()
        let stream = Task {
            try await client.watch(apply: { _, _, _ in }, status: { _ = status.add($0) })
        }
        do { try await waitForWatch { status.values.contains(.current) } }
        catch { stream.cancel(); throw error }
        return stream
    }

    private static func respond(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply,
                                service: ScriptedService, command: String) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/projects/p/epics") where WatchFixture.args(request)["epic_id"] == "epic":
            reply.json(["data": ["groups": [["id": "epic", "project_id": "p", "archived": false]]]])
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": command, "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/task_create"):
            guard service.verifiesCommand(request, projectIDInBody: true),
                  request.fields["project_id"] as? String == "p", request.fields["epic_id"] as? String == "epic",
                  request.fields["title"] as? String == "Draft to reconnect" else {
                reply.json(403, ["error": ["code": "OWNER_PROOF_REFUSED"]])
                return true
            }
            reply.send(503)
        case ("GET", "/v1/commands/" + command):
            reply.json(["command_id": command, "command_outcome": "committed",
                        "data": ["id": "new-ticket", "project_id": "p", "epic_id": "epic"]])
        default: return false
        }
        return true
    }
}
