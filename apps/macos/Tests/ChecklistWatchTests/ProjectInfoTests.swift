import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistPreferences
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTrustedControls
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceSettings
@testable import ChecklistWorkspaceWindow
import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class ProjectInfoTests: XCTestCase {
    func testProjectInfoReadsAndTheOnlyEditableFieldKeepsItsRevision() async throws {
        let revision = Record<Bool>()
        let submissions = Record<Bool>()
        let fixture = try WatchFixture { request, reply, service in
            switch (request.method, request.path) {
            case ("GET", "/v1/projects"): WatchFixture.projects(reply)
            case ("GET", "/v1/projects/p/settings"):
                let changed = !revision.values.isEmpty
                reply.json(["data": ["id": "p", "revision": changed ? 9 : 8, "settings_revision": 4,
                                     "policy": ["agent_rule_changes": "owner_only"]]])
            case ("POST", "/v1/command-admissions"):
                reply.json(["command_id": UUID().uuidString.lowercased(),
                            "command_admission": ScriptedService.randomSecret()], headers: ["Cache-Control": "no-store"])
            case ("POST", "/v1/commands/project_settings_save"):
                let fields = request.fields
                let valid = service.verifiesCommand(request, projectIDInBody: true) &&
                    Set(fields.keys) == ["project_id", "expected_revision", "policy"] &&
                    (fields["project_id"] as? String) == "p" && (fields["expected_revision"] as? Int) == 8 &&
                    (fields["policy"] as? [String: String]) == ["agent_rule_changes": "allowed"]
                submissions.add(valid)
                guard valid, let command = request.headers["checklist-command-id"] else { return false }
                reply.json(["command_id": command, "command_outcome": "succeeded", "data": ["id": "p"]])
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let project = WatchID("p", "p")
        let settings = try await fixture.client.watchRead(["v1", "projects", "p", "settings"], project: "p")
        XCTAssertEqual(AgentRule(settings), .ownerOnly)

        fixture.device.permit()
        try await AgentRule.allowed.save(fixture.client, project: project, observed: settings)
        XCTAssertEqual(submissions.values, [true])

        revision.add(true)
        do {
            try await AgentRule.allowed.save(fixture.client, project: project, observed: settings)
            XCTFail("A changed project revision must stop the save")
        } catch { XCTAssertEqual(WatchIssue(error), .changed) }
        XCTAssertEqual(submissions.values, [true])
    }
}
