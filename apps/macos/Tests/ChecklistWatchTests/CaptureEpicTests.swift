import ChecklistTestFixtures
import ChecklistOwner
@testable import ChecklistCapture
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistPreferences
@testable import ChecklistProjectSettings
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistTransport
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
final class CaptureEpicTests: XCTestCase {
    @MainActor func testInlineEpicRecoversAndSelectsExactResultWithProjectDefaults() async throws {
        let backend = CaptureEpicFixture()
        let fixture = try WatchFixture { request, reply, service in backend.respond(request, reply, service) }
        defer { fixture.server.close() }
        let watch = try await fixture.start(WatchModel())
        defer { watch.cancel() }

        let initial = CaptureEditor(client: fixture.client, draftID: "workspace-a")
        await initial.restore(initialProject: "p")
        await initial.readProject(.init(id: "p", title: "Project P"))
        XCTAssertEqual(initial.kind, .bug)
        initial.draft.title = "A concrete ticket"
        initial.draft.epicDraft = CaptureEpicDraft(name: "Release blockers")
        fixture.device.permit()
        await initial.createEpic()
        XCTAssertEqual(initial.draft.epicDraft?.pending, true)
        XCTAssertEqual(initial.draft.epic, "")

        let replacement = CaptureEditor(client: fixture.client, draftID: "workspace-a")
        await replacement.restore(initialProject: "q")
        await replacement.createEpic()
        XCTAssertEqual(replacement.draft.project, "p")
        XCTAssertNil(replacement.draft.epicDraft)
        XCTAssertEqual(replacement.draft.epic, "new-epic")
        XCTAssertEqual(replacement.epics.map(\.id), ["new-epic"])
        XCTAssertEqual(backend.events.values, ["create", "recover"])
        let independent = try await TicketCapture.restore(using: fixture.client, draftID: "workspace-b")
        XCTAssertNil(independent)
    }
}

private struct CaptureEpicFixture: Sendable {
    let command = UUID().uuidString.lowercased()
    let events = Record<String>()

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/projects/p/epics"): reply.json(["data": ["groups": []]], headers: ["Cache-Control": "no-store"])
        case ("GET", "/v1/projects/p/settings"): settings(reply)
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": command, "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/epic_create"): create(request, reply, service)
        case ("GET", "/v1/commands/" + command): recover(reply)
        default: return false
        }
        return true
    }

    private func settings(_ reply: LoopbackHTTPS.Reply) {
        reply.json(["data": ["id": "p", "capture_defaults": [
            "enabled_kinds": ["work", "bug"], "default_kind": "bug", "starter_overrides": [],
        ]]], headers: ["Cache-Control": "no-store"])
    }

    private func create(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        guard service.verifiesCommand(request, projectIDInBody: true),
              request.fields["name"] as? String == "Release blockers" else { reply.send(403); return }
        events.add("create")
        reply.send(503)
    }

    private func recover(_ reply: LoopbackHTTPS.Reply) {
        events.add("recover")
        reply.json(["command_id": command, "command_outcome": "succeeded",
                    "data": ["id": "new-epic", "project_id": "p", "name": "Release blockers", "archived": false]])
    }
}
