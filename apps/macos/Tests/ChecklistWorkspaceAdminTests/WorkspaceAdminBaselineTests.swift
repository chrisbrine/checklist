import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceSettings
import Foundation
import XCTest

/// Baseline non-empty verification suite for CL-912 (Ticket 4: Storage & rare Media administration).
/// Confirms native settings and storage targets stay decoupled from web modules before Ticket 4 expands coverage.
final class WorkspaceAdminBaselineTests: XCTestCase {
    func testNativeSettingsRuleHandoffStaysFailClosedWithoutClient() {
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: .allowed, connected: true, hasClient: false))
        XCTAssertFalse(WorkspaceSettingsHandoff.allowsRuleEdit(rule: nil, connected: true, hasClient: true))
    }

    func testSettingsTargetRejectsEmptyRoster() {
        XCTAssertNil(WorkspaceSettingsHandoff.resolve(projectID: "project-admin", visibleProjects: [], connected: true))
    }
}
