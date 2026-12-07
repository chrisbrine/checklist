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

    private static let route = "/v1/projects/\(ProjectSettingsFixture.project)/settings"
}
