import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceProjectAdmin

@MainActor
final class ProjectVisitTests: XCTestCase {
    func testRefreshingContextKeepsEachWindowsSectionAndSharesOnlyDraftedValues() async throws {
        let service = ProjectService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let first = TestPrompts().desk(fixture.client)
            let second = TestPrompts().desk(fixture.client)
            _ = try await first.read()
            _ = try await second.read()
            _ = try await first.propose("show_context")
            let identity = ["name": "Meadow", "prefix": "ME", "symbol": "leaf", "accent": "teal"]
            _ = try await second.draft("edit_identity", values: identity)
            let before = try XCTUnwrap(second.saved)
            // A refresh may beat the page's first debounced brief edit.
            let refreshed = try await first.read()
            XCTAssertEqual(first.editor?.section, .context)
            XCTAssertTrue(refreshed.json.contains("edit_context_0"))
            let retained = try await fixture.client.draft(for: first.target)
            XCTAssertEqual(retained, before)
            _ = try await first.draft("edit_context_0", values: ["brief": "Keep both"])
            let other = try await second.read()
            XCTAssertEqual(second.editor?.section, .identity)
            XCTAssertTrue(other.json.contains("Meadow"))
            let saved = try await fixture.client.draft(for: first.target)
            let draft = try JSONDecoder().decode(SettingsDraft.self, from: XCTUnwrap(saved))
            XCTAssertEqual(draft.fields["name"], .string("Meadow"))
            XCTAssertEqual(draft.fields["brief"], .string("Keep both"))
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(service.effects.values.isEmpty)
        }
    }

    func testReturningToInheritedBugChecksLeavesNoDraftAndAllowsAccessConfirmation() async throws {
        let service = ProjectService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let prompts = TestPrompts()
            let desk = prompts.desk(fixture.client)
            _ = try await desk.read()
            try await customizeBugChecks(desk)
            _ = try await desk.propose("reset_checks")
            let remaining = try await fixture.client.draft(for: desk.target)
            XCTAssertNil(remaining)
            prompts.agree = false
            let cancelled = try await desk.propose("change_rule")
            XCTAssertTrue(cancelled.json.contains("cancelled"))
            XCTAssertEqual(prompts.messages.count, 1)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(service.effects.values.isEmpty)
        }
    }

    func testResettingRestoredBugChecksKeepsOnlyTheUnrelatedBrief() async throws {
        let service = ProjectService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = TestPrompts().desk(fixture.client)
            _ = try await desk.read()
            _ = try await desk.propose("show_context")
            _ = try await desk.draft("edit_context_0", values: ["brief": "Keep this brief"])
            try await customizeBugChecks(desk)
            desk.end()
            _ = try await desk.read()
            _ = try await desk.propose("reset_checks")
            let saved = try await fixture.client.draft(for: desk.target)
            let draft = try JSONDecoder().decode(SettingsDraft.self, from: XCTUnwrap(saved))
            XCTAssertEqual(draft.fields, ["brief": .string("Keep this brief")])
            XCTAssertTrue(service.effects.values.isEmpty)
        }
    }

    func testRequirementsLinkOpensWorkflowOnceWithoutReplacingARecoveredDraft() async throws {
        let service = ProjectService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = ProjectAdminDesk(client: fixture.client, projectID: "alpine", authorized: { true },
                                        refresh: {}, openRequirements: true)
            _ = try await desk.read()
            XCTAssertEqual(desk.editor?.section, .workflow)
            _ = try await desk.propose("show_context")
            _ = try await desk.draft("edit_context_0", values: ["brief": "Keep this brief"])
            _ = try await desk.read()
            XCTAssertEqual(desk.editor?.section, .context)
            desk.end()
            let reopened = ProjectAdminDesk(client: fixture.client, projectID: "alpine", authorized: { true },
                                            refresh: {}, openRequirements: true)
            let page = try await reopened.read()
            XCTAssertEqual(reopened.editor?.section, .context)
            XCTAssertTrue(page.json.contains("Keep this brief"))
            XCTAssertTrue(service.effects.values.isEmpty)
        }
    }

    private func customizeBugChecks(_ desk: ProjectAdminDesk) async throws {
        _ = try await desk.propose("show_workflow")
        _ = try await desk.draft("select_kind", values: ["kind": "bug"])
        let customized = try await desk.propose("customize_checks")
        XCTAssertTrue(customized.json.contains("reset_checks"))
        XCTAssertNotNil(desk.saved)
    }
}
