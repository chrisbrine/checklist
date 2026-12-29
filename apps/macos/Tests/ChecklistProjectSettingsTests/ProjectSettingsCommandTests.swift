import ChecklistTestFixtures
import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectSettingsCommandTests: XCTestCase {
    func testCreateIdentityClearAndArchiveUseExactSignedFields() async throws {
        let fixture = try ProjectSettingsFixture()
        let commits = Record<String>()
        fixture.configure { request, reply in
            if request.path == "/v1/projects" {
                fixture.catalog(reply)
                return true
            }
            guard request.path.hasPrefix("/v1/commands/") else { return false }
            _ = commits.add(request.path)
            return fixture.command(request, reply, data: ProjectSettingsFixture.row(8))
        }
        try await fixture.run { channel in
            let project = ProjectSettingsFixture.project
            let observed = try await channel.project(project)
            let basis = try ProjectRevision(observed, project: project)
            var identity = ProjectIdentity(observed)
            identity.name = "Build Workshop"
            identity.prefix = "bw"
            let create = ProjectCommand(method: "project_create", project: nil, subject: "new-project", fields: identity.fields)
            fixture.device.permit(5)
            for command in [create, .edit(basis, identity.fields), .bound("project_icon_clear", basis),
                            .archive(basis, archived: true), .archive(basis, archived: false)] {
                guard case .committed(_, let data) = try await channel.send(command) else { return XCTFail("Expected receipt") }
                XCTAssertEqual(data["revision"].integer, 8)
            }
        }
        XCTAssertEqual(commits.values.count, 5)
        let create = try XCTUnwrap(fixture.posts("/v1/commands/project_create").only)
        XCTAssertEqual(Set(create.fields.keys), ["name", "key_prefix", "icon", "accent"])
        XCTAssertEqual(create.fields["key_prefix"] as? String, "BW")
        let edit = try XCTUnwrap(fixture.posts("/v1/commands/project_edit").only)
        XCTAssertEqual(Set(edit.fields.keys), ["project_id", "expected_revision", "name", "key_prefix", "icon", "accent"])
        XCTAssertEqual(edit.fields["expected_revision"] as? Int, 7)
        let clear = try XCTUnwrap(fixture.posts("/v1/commands/project_icon_clear").only)
        XCTAssertEqual(Set(clear.fields.keys), ["project_id", "expected_revision"])
        XCTAssertEqual(fixture.posts("/v1/commands/project_archive").compactMap { $0.fields["archived"] as? Bool }, [true, false])
    }

    func testChangedRevisionAfterPresenceNeverSignsOrPosts() async throws {
        let fixture = try ProjectSettingsFixture()
        let reads = Record<Int>()
        fixture.configure { request, reply in
            guard request.path == "/v1/projects" else { return false }
            let count = reads.add(1)
            fixture.catalog(reply, revision: count == 3 ? 8 : 7)
            return true
        }
        try await fixture.run { channel in
            let project = ProjectSettingsFixture.project
            let basis = try await ProjectRevision(channel.project(project), project: project)
            let signatures = fixture.device.signaturesProduced
            fixture.device.permit()
            do {
                _ = try await channel.send(.bound("project_icon_clear", basis))
                XCTFail("Stale action was accepted")
            } catch {
                XCTAssertEqual(error as? ClientError, .stale)
            }
            XCTAssertEqual(fixture.device.signaturesProduced, signatures)
            XCTAssertEqual(reads.values.count, 3)
        }
        XCTAssertTrue(fixture.posts("/v1/commands/project_icon_clear").isEmpty)
    }

    func testPolicyAppliesOnlyMatchingPreviewAndPreservesRuleSwitch() async throws {
        let fixture = try ProjectSettingsFixture()
        let ready: [String: WatchValue] = ["id": .string(ProjectSettingsFixture.fileID),
            "digest": .string(String(repeating: "a", count: 64)), "revision": .integer(1),
            "project_revision": .integer(7), "project_id": .string(ProjectSettingsFixture.project),
            "mode": .string("checkpoint_active")]
        fixture.configure { request, reply in
            switch request.path {
            case "/v1/projects":
                fixture.catalog(reply)
                return true
            case "/v1/commands/policy_propose":
                let encoded = try! JSONEncoder().encode(ready)
                let data = try! JSONSerialization.jsonObject(with: encoded) as! [String: Any]
                return fixture.command(request, reply, data: data)
            case "/v1/commands/policy_apply":
                return fixture.command(request, reply, data: ProjectSettingsFixture.row(8))
            default: return false
            }
        }
        try await fixture.run { channel in
            let project = ProjectSettingsFixture.project
            let row = try await channel.project(project)
            let basis = try ProjectRevision(row, project: project)
            var draft = ProjectWorkflowDraft(row["policy"])
            draft.setPreset("codex_led")
            let change = ProjectPolicyChange(policy: draft.wire, mode: "checkpoint_active")
            fixture.device.permit(2)
            guard case .committed(_, let data) = try await channel.send(change.propose(basis)) else {
                return XCTFail("Expected proposal")
            }
            let preview = try ProjectPolicyPreview(data, draft: change, basis: basis)
            XCTAssertThrowsError(try preview.apply(basis, reason: "Test policy", current: .init(policy: draft.wire, mode: "future_attempts")))
            let applied = try preview.apply(basis, reason: "Test policy", current: change)
            _ = try await channel.send(applied)
        }
        let proposal = try XCTUnwrap(fixture.posts("/v1/commands/policy_propose").only)
        XCTAssertEqual((proposal.fields["policy"] as? [String: Any])?["agent_rule_changes"] as? String, "owner_only")
        let apply = try XCTUnwrap(fixture.posts("/v1/commands/policy_apply").only)
        XCTAssertEqual(Set(apply.fields.keys), ["project_id", "expected_revision", "proposal_id", "digest", "reason"])
        XCTAssertEqual(apply.fields["expected_revision"] as? Int, 7)
        XCTAssertEqual(apply.fields["proposal_id"] as? String, ProjectSettingsFixture.fileID)
    }
}

private extension Array {
    var only: Element? { count == 1 ? first : nil }
}
