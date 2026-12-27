import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspaceSettings
import Foundation
import XCTest

final class WorkspaceSettingsTests: XCTestCase {
    func testAgentRuleParsesAllowedAndOwnerOnlySettings() {
        let ownerOnly = WatchValue.object(["policy": .object(["agent_rule_changes": .string("owner_only")])])
        let allowed = WatchValue.object(["policy": .object(["agent_rule_changes": .string("allowed")])])
        let missing = WatchValue.object([:])

        XCTAssertEqual(AgentRule(ownerOnly), .ownerOnly)
        XCTAssertEqual(AgentRule(allowed), .allowed)
        XCTAssertNil(AgentRule(missing))
    }

    func testSettingsHandoffRequiresConnectionAndVisibleProject() {
        let row = WatchRow(
            WatchValue.object(["id": .string("project-a"), "name": .string("Alpha")]),
            project: "project-a"
        )!
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "project-a", visibleProjects: [row], connected: false))
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "project-b", visibleProjects: [row], connected: true))

        let target = WorkspaceSettingsHandoff.resolve(projectID: "project-a", visibleProjects: [row], connected: true)
        XCTAssertEqual(target?.projectID, "project-a")
        XCTAssertEqual(target?.title, "Alpha")
        XCTAssertTrue(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .ownerOnly, connected: true, hasClient: true))
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .ownerOnly, connected: false, hasClient: true))
    }
}
