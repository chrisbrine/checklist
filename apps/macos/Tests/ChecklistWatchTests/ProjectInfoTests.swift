import Foundation
import XCTest
@testable import ChecklistApp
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
            case ("GET", "/v1/tickets"), ("GET", "/v1/projects/p/tickets"):
                reply.json(WatchFixture.page(tasks: []))
            case ("GET", "/v1/projects/p/settings"):
                let changed = !revision.values.isEmpty
                reply.json(["data": ["id": "p", "revision": changed ? 9 : 8, "settings_revision": 4,
                                     "policy": ["agent_rule_changes": "owner_only"]]])
            case ("GET", "/v1/projects/p/policy"):
                reply.json(["data": ["revision": 6, "policy": ["routing_preset": "shared"]]])
            case ("GET", "/v1/projects/p/taxonomy"):
                reply.json(["data": ["revision": 4, "statuses": [[
                    "id": "queue", "category": "queued", "name": "Queued", "origin": "agent",
                ]], "tags": []]])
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
        model.selectProject(project)
        model.open(.project(project))
        try await waitForWatch { model.detail.value != nil }
        let detail = try XCTUnwrap(model.detail.value)
        XCTAssertEqual(detail.sections["Effective rules"]?["revision"].integer, 6)
        XCTAssertEqual(detail.sections["Taxonomy"]?["statuses"].array.first?.text("origin"), "agent")
        XCTAssertEqual(AgentRule(detail.primary), .ownerOnly)

        fixture.device.permit()
        try await AgentRule.allowed.save(fixture.client, project: project, observed: detail.primary)
        XCTAssertEqual(submissions.values, [true])

        revision.add(true)
        do {
            try await AgentRule.allowed.save(fixture.client, project: project, observed: detail.primary)
            XCTFail("A changed project revision must stop the save")
        } catch { XCTAssertEqual(WatchIssue(error), .changed) }
        XCTAssertEqual(submissions.values, [true])
    }
}
