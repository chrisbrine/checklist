import ChecklistTestFixtures
import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class VerifiedWorkspaceTests: XCTestCase {
    func testWorkspaceUsesTheExactOwnerSettingsProjection() async throws {
        let fixture = try ProjectSettingsFixture()
        fixture.configure { request, reply in
            guard request.method == "GET", request.path == Self.route else { return false }
            reply.json(["data": [
                "id": ProjectSettingsFixture.project,
                "workspace_label": "Older catalog label",
                "workspace_binding": ["revision": 3, "label": "Warbler workspace"],
            ]], headers: ProjectSettingsFixture.noStore)
            return true
        }
        try await fixture.run { channel in
            let label = try await channel.verifiedWorkspaceLabel(project: ProjectSettingsFixture.project)
            XCTAssertEqual(label, "Warbler workspace")
        }
        XCTAssertEqual(fixture.server.requests.filter { $0.path == Self.route }.count, 1)
    }

    func testMissingWorkspaceSettingsReadsOnceAndLeavesTheBindingEmpty() async throws {
        for status in [404, 501] {
            let fixture = try ProjectSettingsFixture()
            fixture.configure { request, reply in
                guard request.path == Self.route else { return false }
                reply.send(status)
                return true
            }
            try await fixture.run { channel in
                let label = try await channel.verifiedWorkspaceLabel(project: ProjectSettingsFixture.project)
                XCTAssertNil(label)
            }
            XCTAssertEqual(fixture.server.requests.filter { $0.path == Self.route }.count, 1)
        }
    }

    func testWorkspaceReadRejectsMismatchedProjectAndPreservesScopeRefusal() async throws {
        let fixture = try ProjectSettingsFixture()
        let cases = Record<Int>()
        fixture.configure { request, reply in
            guard request.path == Self.route else { return false }
            cases.add(1)
            if cases.values.count == 1 {
                reply.json(["data": ["id": "other-project", "workspace_binding": ["revision": 3, "label": "Other workspace"]]],
                           headers: ProjectSettingsFixture.noStore)
            } else {
                reply.json(404, ["error": ["code": "SCOPE_DENIED"]], headers: ProjectSettingsFixture.noStore)
            }
            return true
        }
        try await fixture.run { channel in
            for error in [ClientError.stale, .refused(status: 404, code: "SCOPE_DENIED")] {
                do {
                    _ = try await channel.verifiedWorkspaceLabel(project: ProjectSettingsFixture.project)
                    XCTFail("The workspace read must keep the exact project")
                } catch let actual as ClientError {
                    XCTAssertEqual(actual, error)
                }
            }
        }
        XCTAssertEqual(cases.values.count, 2)
    }

    func testNewProjectAndFolderBindingInstructionsOmitCommandIDAndSeparateSteps() throws {
        let origin = try ServerOrigin("https://checklist.example")
        var identity = ProjectIdentity()
        identity.name = "Orbit Studio"
        identity.prefix = "orb"
        let create = try ProjectSetupGuidance.createInstruction(identity: identity, origin: origin)
        XCTAssertTrue(create.contains("Omit `command_id` on a fresh MCP write"))
        XCTAssertTrue(create.contains("command_status"))
        XCTAssertTrue(create.contains("project_resolve"))
        XCTAssertTrue(create.contains("project_workspace_bind"))
        XCTAssertTrue(create.contains("session_attach_task"))
        XCTAssertTrue(create.contains("work_claim"))
        XCTAssertFalse(create.contains("fresh UUID"))
        let createPayload = try XCTUnwrap(create.split(separator: "\n").first { $0.hasPrefix("{") })
        let createArgs = try JSONDecoder().decode([String: WatchValue].self, from: Data(createPayload.utf8))
        XCTAssertEqual(createArgs, ["name": .string("Orbit Studio"), "key_prefix": .string("ORB"),
                                    "icon": .string("folder"), "accent": .string("teal")])
        XCTAssertThrowsError(try ProjectSetupGuidance.createInstruction(identity: ProjectIdentity(), origin: origin))

        let projectID = "2121ffdc-c7d8-4b7c-bd06-dc05a6e966dd"
        let bind = try ProjectSetupGuidance.workspaceBindInstruction(projectID: projectID, origin: origin)
        XCTAssertTrue(bind.contains("project_workspace_bind"))
        XCTAssertTrue(bind.contains("omit `command_id`"))
        XCTAssertTrue(bind.contains("project_resolve"))
        XCTAssertTrue(bind.contains("never repeat `project_create`"))
        XCTAssertTrue(bind.contains("session_attach_task"))
        XCTAssertTrue(bind.contains("work_claim"))
        let bindPayload = try XCTUnwrap(bind.split(separator: "\n").first { $0.hasPrefix("{") })
        let bindArgs = try JSONDecoder().decode([String: WatchValue].self, from: Data(bindPayload.utf8))
        XCTAssertEqual(bindArgs, ["project_id": .string(projectID)])
        for invalid in ["", "not-a-uuid", "../other", "release-workshop"] {
            XCTAssertThrowsError(try ProjectSetupGuidance.workspaceBindInstruction(projectID: invalid, origin: origin))
        }
    }

    private static let route = "/v1/projects/\(ProjectSettingsFixture.project)/settings"
}
