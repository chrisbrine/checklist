import ChecklistProjectSettings
@testable import ChecklistTestFixtures
import ChecklistTransport
import ChecklistWatchCore
@testable import ChecklistWorkspaceSettings
import Foundation
import XCTest

final class WorkspaceSettingsTests: XCTestCase {
    func testOnlyAnUnambiguousProjectInTheLiveRosterCanOpenSettings() throws {
        let active = try row("project-a")
        let archived = try row("project-z", archived: true)
        let wrong = try XCTUnwrap(WatchRow(.object(["id": .string("ticket-a")]), project: "project-a"))
        let rows = [active, archived]
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "project-a", visibleProjects: rows, connected: false))
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "project-a", visibleProjects: [wrong], connected: true))
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "project-a", visibleProjects: [active, active], connected: true))
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "missing", visibleProjects: rows, connected: true))
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "", visibleProjects: rows, connected: true))
        let target = WorkspaceSettingsHandoff.resolve(projectID: "project-z", visibleProjects: rows, connected: true)
        XCTAssertEqual(target?.projectID, "project-z")
        XCTAssertEqual(target?.row, archived)
        XCTAssertEqual(target?.row.title, "Studio")
        XCTAssertEqual(Set(ProjectSettingsTab.allCases), [.identity, .work, .taxonomy, .storage, .media])
    }

    func testReopenReadsExactArchivedProjectAndRefusesChangedOrRevokedTargetWithoutWriting() async throws {
        let revisions = Record<Int>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/projects", request.query == "include_archived=true" else { return false }
            let revision = revisions.values.last ?? 7
            var projects: [[String: Any]] = [["id": "other", "name": "Studio", "revision": 7]]
            if revision > 0 {
                projects.append(["id": "project-z", "name": "Studio", "revision": revision, "archived": true])
            }
            OwnerFixture.respond(reply, data: ["projects": projects])
            return true
        }
        try await fixture.withSession { _ in
            let previous = try row("project-z", archived: true)
            let target = try XCTUnwrap(WorkspaceSettingsHandoff.resolve(
                projectID: "project-z", visibleProjects: [previous], connected: true))
            let live = try await target.refreshed(using: fixture.client)
            XCTAssertEqual(live.row, previous)
            revisions.add(8)
            do { _ = try await target.refreshed(using: fixture.client); XCTFail("Stale project opened") }
            catch { XCTAssertEqual(WatchIssue(error), .changed) }
            revisions.add(0)
            do { _ = try await target.refreshed(using: fixture.client); XCTFail("Missing project opened") }
            catch { XCTAssertEqual(WatchIssue(error), .denied) }
        }
        XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
    }

    func testAgentRuleRequiresKnownPolicyAndLiveClient() {
        XCTAssertEqual(AgentRule(.object(["policy": .object(["agent_rule_changes": .string("allowed")])])), .allowed)
        XCTAssertEqual(AgentRule(.object(["policy": .object(["agent_rule_changes": .string("owner_only")])])), .ownerOnly)
        XCTAssertNil(AgentRule(.object(["policy": .object(["agent_rule_changes": .string("unknown")])])))
        XCTAssertNil(AgentRule(.null))
        XCTAssertTrue(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .ownerOnly, connected: true, hasClient: true))
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .ownerOnly, connected: true, hasClient: true, archived: true))
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .allowed, connected: true, hasClient: true, archived: true))
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .allowed, connected: true, hasClient: false))
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: nil, connected: true, hasClient: true))
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .allowed, connected: false, hasClient: true))
    }

    private func row(_ id: String, archived: Bool = false) throws -> WatchRow {
        try XCTUnwrap(WatchRow(wire(["id": id, "name": "Studio", "revision": 7, "archived": archived]), project: id))
    }
}
