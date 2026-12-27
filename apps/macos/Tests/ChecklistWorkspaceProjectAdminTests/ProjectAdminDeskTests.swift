import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceProjectAdmin

@MainActor
final class ProjectAdminDeskTests: XCTestCase {
    private let identity = ["name": "Meadow", "prefix": "ME", "symbol": "leaf", "accent": "teal"]

    func testSavingIdentityKeepsUnrelatedBriefAcrossRestart() async throws {
        try await opened { service, fixture, _, desk in
            _ = try await desk.propose("show_context")
            _ = try await desk.draft("edit_context_0", values: ["brief": "Finish the new section"])
            _ = try await desk.propose("show_identity")
            _ = try await desk.draft("edit_identity", values: identity)
            fixture.device.permit()
            _ = try await desk.propose("save_identity")
            XCTAssertEqual(service.effects.values.count, 1)
            desk.end()
            let restored = try await desk.read()
            XCTAssertFalse(restored.json.contains("Meadow"))
            let context = try await desk.propose("show_context")
            XCTAssertTrue(context.json.contains("Finish the new section"))
        }
    }

    func testUnfinishedTaxonSurvivesNavigationAndCannotBeRetiredInstead() async throws {
        try await opened { service, _, _, desk in
            _ = try await desk.propose("show_statuses")
            _ = try await desk.propose("open_0")
            _ = try await desk.draft("edit_status", values: ["name": "Testing soon", "order": "0", "color": "blue"])
            _ = try await desk.propose("show_context")
            let other = try await desk.propose("show_tags")
            XCTAssertTrue(other.json.contains("Save or cancel"))
            let status = try await desk.propose("show_statuses")
            XCTAssertTrue(status.json.contains("Testing soon"))
            let retirement = try await desk.propose("preview_retirement")
            XCTAssertTrue(retirement.json.contains("refused"))
            XCTAssertTrue(service.effects.values.isEmpty)
        }
    }

    func testTrustedRuleChangeAndFolderStayWithNativeOwner() async throws {
        try await opened { service, fixture, prompts, desk in
            prompts.folder = URL(fileURLWithPath: "/Users/private/Workshop")
            let chosen = try await desk.propose("choose_folder")
            XCTAssertTrue(chosen.json.contains("Workshop"))
            XCTAssertFalse(chosen.json.contains("private"))
            let workflow = try await desk.propose("show_workflow")
            XCTAssertTrue(workflow.json.contains("Owner only"))
            prompts.agree = false
            let cancelled = try await desk.propose("change_rule")
            XCTAssertTrue(cancelled.json.contains("cancelled"))
            XCTAssertTrue(service.effects.values.isEmpty)
            prompts.agree = true
            fixture.device.permit()
            _ = try await desk.propose("change_rule")
            XCTAssertTrue(prompts.messages.last?.contains("Allow agents") == true)
            let post = try XCTUnwrap(fixture.requests("/v1/commands/project_settings_save").first)
            XCTAssertEqual(Set(post.fields.keys), ["project_id", "expected_revision", "policy"])
            XCTAssertEqual(post.fields["policy"] as? [String: String], ["agent_rule_changes": "allowed"])
            XCTAssertEqual(post.fields["expected_revision"] as? Int, 7)
            XCTAssertEqual(service.effects.values.count, 1)
        }
    }

    func testChangedRevisionOrAccessDuringConsentNeverSigns() async throws {
        try await opened { service, fixture, prompts, desk in
            _ = try await desk.draft("edit_identity", values: identity)
            prompts.onConfirmation = { service.revisions.add(8) }
            let response = try await desk.propose("save_identity")
            XCTAssertTrue(response.json.contains("stale"))
            _ = try await desk.propose("discard_draft")
            prompts.onConfirmation = { prompts.connected = false }
            do {
                _ = try await desk.propose("archive")
                XCTFail("Access changed")
            } catch { XCTAssertFalse(desk.authorized) }
            XCTAssertNil(desk.editor)
            XCTAssertNil(desk.saved)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(service.effects.values.isEmpty)
            desk.end()
            desk.end()
        }
    }

    func testLostSignedReplySurvivesRestartWithoutReplay() async throws {
        let service = ProjectService()
        service.lost.add(true)
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let prompts = TestPrompts()
            let desk = prompts.desk(fixture.client)
            _ = try await desk.read()
            _ = try await desk.draft("edit_identity", values: identity)
            desk.end()
            let restored = try await desk.read()
            XCTAssertTrue(restored.json.contains("Meadow"))
            fixture.device.permit()
            let pending = try await desk.propose("save_identity")
            XCTAssertTrue(pending.json.contains("check_result"))
            _ = try await desk.propose("save_identity")
            let post = try XCTUnwrap(fixture.requests("/v1/commands/project_edit").first)
            XCTAssertEqual(post.fields["key_prefix"] as? String, "ME")
            XCTAssertEqual(post.fields["expected_revision"] as? Int, 7)
            desk.end()
            await fixture.client.close()
            let replacement = try await fixture.reopen()
            let stream = try await fixture.startStream(replacement)
            defer { stream.cancel() }
            let next = prompts.desk(replacement)
            let page = try await next.read()
            XCTAssertTrue(page.json.contains("check_result"))
            let done = try await next.propose("check_result")
            XCTAssertTrue(done.json.contains("recorded"))
            XCTAssertEqual(service.effects.values.count, 1)
            let remaining = try await replacement.featureCommand(for: next.target)
            XCTAssertNil(remaining)
            await replacement.close()
        }
    }

    func testWorkflowApplyIsInvalidatedByAnEdit() async throws {
        let service = ProjectService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = TestPrompts().desk(fixture.client)
            _ = try await desk.read()
            _ = try await desk.propose("show_workflow")
            _ = try await desk.propose("customize_checks")
            fixture.device.permit()
            let preview = try await desk.propose("preview_workflow")
            XCTAssertTrue(preview.json.contains("apply_workflow"))
            let changed = try await desk.draft("edit_mode", values: ["mode": "checkpoint_active"])
            XCTAssertFalse(changed.json.contains("apply_workflow"))
            _ = try await desk.propose("apply_workflow")
            XCTAssertTrue(fixture.requests("/v1/commands/policy_apply").isEmpty)
            let sent = try XCTUnwrap(fixture.requests("/v1/commands/policy_propose").first)
            let policy = try XCTUnwrap(sent.fields["policy"] as? [String: Any])
            XCTAssertEqual(policy["agent_rule_changes"] as? String, "owner_only")
        }
    }

    func testRemapRefusesAChangedTicketAndSendsOnlyTheVerifiedSet() async throws {
        try await opened { service, fixture, prompts, desk in
            for revision in [5, 5] {
                _ = try await desk.propose("show_statuses")
                _ = try await desk.propose("open_0")
                let page = try await desk.propose("preview_retirement")
                XCTAssertTrue(page.json.contains("AL-1"))
                XCTAssertFalse(page.json.contains("record-"))
                XCTAssertFalse(page.json.contains("Done"))
                _ = try await desk.draft("edit_remap", values: ["target": "target_0"])
                prompts.onConfirmation = { service.ticketRevisions.add(revision) }
                fixture.device.permit()
                _ = try await desk.propose("retire_status")
            }
            XCTAssertEqual(service.effects.values.count, 1)
            let post = try XCTUnwrap(fixture.requests("/v1/commands/status_retire").first)
            XCTAssertEqual(post.fields["remap_target_status_id"] as? String, "record-1")
            XCTAssertEqual(post.fields["expected_task_revisions"] as? [String: Int], ["t1": 5])
        }
    }

    private func opened(_ inspect: @MainActor (ProjectService, OwnerFixture, TestPrompts, ProjectAdminDesk) async throws -> Void) async throws {
        let service = ProjectService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let prompts = TestPrompts()
            let desk = prompts.desk(fixture.client)
            _ = try await desk.read()
            try await inspect(service, fixture, prompts, desk)
        }
    }
}
