import ChecklistTestFixtures
import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectContextTests: XCTestCase {
    func testContextSaveSignsOnlyChangedFieldsWithLiveRevision() async throws {
        let fixture = try ProjectSettingsFixture()
        fixture.configure { request, reply in
            switch request.path {
            case "/v1/projects":
                reply.json(["data": ["projects": [Self.projectRow()]]], headers: ProjectSettingsFixture.noStore)
                return true
            case Self.route:
                return fixture.command(request, reply, data: ProjectSettingsFixture.row(8))
            default: return false
            }
        }
        try await fixture.run { channel in
            let project = ProjectSettingsFixture.project
            let row = try await channel.project(project)
            let basis = try ProjectRevision(row, project: project)
            let observed = ProjectContextDraft(row)
            XCTAssertNil(observed.command(from: observed, basis: basis))
            var draft = observed
            draft.decisions[1].body = "Changed review direction"
            draft.decisions[1].kinds = ["asset", "question"]
            let command = try XCTUnwrap(draft.command(from: observed, basis: basis))
            fixture.device.permit()
            guard case .finished(let row) = try await ProjectStep.saveContext(command, through: channel) else {
                return XCTFail("Expected the final signed result")
            }
            XCTAssertEqual(row["revision"].integer, 8)
        }
        let requests = fixture.posts(Self.route)
        XCTAssertEqual(requests.count, 1)
        let fields = try XCTUnwrap(requests.first?.fields)
        XCTAssertEqual(Set(fields.keys), ["project_id", "expected_revision", "pinned_decisions"])
        XCTAssertEqual(fields["project_id"] as? String, ProjectSettingsFixture.project)
        XCTAssertEqual(fields["expected_revision"] as? Int, 7)
        let pins = try XCTUnwrap(fields["pinned_decisions"] as? [[String: Any]])
        XCTAssertEqual(pins.count, 2)
        XCTAssertEqual(pins[0]["id"] as? String, "keep")
        XCTAssertEqual(pins[0]["task_kinds"] as? [String], ["bug", "work"])
        XCTAssertEqual(pins[0]["tag_ids"] as? [String], ["release"])
        XCTAssertEqual(pins[1]["task_kinds"] as? [String], ["asset", "question"])
        XCTAssertEqual(pins[1]["body"] as? String, "Changed review direction")
        XCTAssertNil(pins[0]["approved_by"])
        XCTAssertNil(pins[1]["revision"])
    }

    func testContextDraftDistinguishesClearingAndOmittingFields() throws {
        let row = try ProjectSettingsFixture.wire(Self.projectRow())
        let basis = try ProjectRevision(row, project: ProjectSettingsFixture.project)
        let observed = ProjectContextDraft(row)
        var briefOnly = observed
        briefOnly.brief = ""
        XCTAssertEqual(briefOnly.command(from: observed, basis: basis)?.fields,
                       ["brief": .string(""), "expected_revision": .integer(7)])
        var clearPins = observed
        clearPins.decisions = []
        XCTAssertEqual(clearPins.command(from: observed, basis: basis)?.fields,
                       ["pinned_decisions": .array([]), "expected_revision": .integer(7)])
        briefOnly.brief = String(repeating: "a", count: 65_537)
        XCTAssertNil(briefOnly.command(from: observed, basis: basis))
    }

    func testContextSaveFencesStaleRevisionBeforeAdmission() async throws {
        let fixture = try ProjectSettingsFixture()
        fixture.configure { request, reply in
            guard request.path == "/v1/projects" else { return false }
            fixture.catalog(reply, revision: 8)
            return true
        }
        try await fixture.run { channel in
            let command = try Self.clearBriefCommand()
            let produced = fixture.device.signaturesProduced
            fixture.device.permit()
            do {
                _ = try await ProjectStep.saveContext(command, through: channel)
                XCTFail("The stale revision was accepted")
            } catch {
                XCTAssertEqual(error as? ClientError, .stale)
            }
            XCTAssertEqual(fixture.device.signaturesProduced, produced)
        }
        XCTAssertTrue(fixture.posts("/v1/command-admissions").isEmpty)
        XCTAssertTrue(fixture.posts(Self.route).isEmpty)
    }

    func testContextUnavailableAndScopeDeniedKeepDistinctOutcomes() async throws {
        let unsupported = try ProjectSettingsFixture()
        unsupported.configure { request, reply in
            if request.path == "/v1/projects" {
                unsupported.catalog(reply)
                return true
            }
            guard request.path == Self.route, let id = request.headers["checklist-command-id"],
                  unsupported.service.verifiesCommand(request, projectIDInBody: true) else { return false }
            reply.json(409, ["command_id": id, "command_outcome": "rejected",
                             "error": ["code": "CONTEXT_CHANGE_UNAVAILABLE"]], headers: ProjectSettingsFixture.noStore)
            return true
        }
        try await unsupported.run { channel in
            unsupported.device.permit()
            guard case .finished(.null) = try await ProjectStep.saveContext(Self.clearBriefCommand(), through: channel) else {
                return XCTFail("An unavailable feature should settle without an error or a retry")
            }
        }
        XCTAssertEqual(unsupported.posts(Self.route).count, 1)

        let denied = try ProjectSettingsFixture()
        denied.configure { request, reply in
            guard request.path == "/v1/projects" else { return false }
            reply.json(404, ["error": ["code": "SCOPE_DENIED"]], headers: ProjectSettingsFixture.noStore)
            return true
        }
        try await denied.run { channel in
            do {
                _ = try await ProjectStep.saveContext(Self.clearBriefCommand(), through: channel)
                XCTFail("Scope refusal was treated as unavailable")
            } catch {
                XCTAssertEqual(error as? ClientError, .refused(status: 404, code: "SCOPE_DENIED"))
            }
        }
        XCTAssertTrue(denied.posts(Self.route).isEmpty)
    }

    private static let route = "/v1/commands/project_settings_save"

    private static func projectRow() -> [String: Any] {
        var row = ProjectSettingsFixture.row()
        row["brief"] = "Decisions for release work"
        row["pinned_decisions"] = [
            ["id": "keep", "body": "Keep the existing process", "task_kinds": ["bug", "work"],
             "tag_ids": ["release"], "approved_by": "worker", "revision": 4],
            ["id": "update", "body": "Review direction", "task_kinds": [], "tag_ids": [], "revision": 2],
        ]
        return row
    }

    private static func clearBriefCommand() throws -> ProjectCommand {
        let row = try ProjectSettingsFixture.wire(projectRow())
        let basis = try ProjectRevision(row, project: ProjectSettingsFixture.project)
        let observed = ProjectContextDraft(row)
        var draft = observed
        draft.brief = ""
        return try XCTUnwrap(draft.command(from: observed, basis: basis))
    }
}
