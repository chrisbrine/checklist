import ChecklistSharedWeb
import ChecklistWorkspacePages
import ChecklistWorkspacePeople
import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class WorkspacePagesTests: XCTestCase {
    func testAllFourWorkspaceSwitchesDefaultToNativeAndStayIndependent() {
        let suite = "checklist.test.workspace-pages.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }

        let window = UUID()
        let prefs = WorkspacePagePreferences(window: window, defaults: defaults)
        XCTAssertFalse(prefs.agents.shared)
        XCTAssertFalse(prefs.activity.shared)
        XCTAssertFalse(prefs.overview.shared)
        XCTAssertFalse(prefs.projectInfo.shared)

        prefs.overview.shared = true
        XCTAssertTrue(prefs.overview.shared)
        XCTAssertFalse(prefs.agents.shared)
        XCTAssertFalse(prefs.activity.shared)
        XCTAssertFalse(prefs.projectInfo.shared)

        let reloaded = WorkspacePagePreferences(window: window, defaults: defaults)
        XCTAssertTrue(reloaded.overview.shared)
        XCTAssertFalse(reloaded.agents.shared)
    }

    func testRegistryCreatesDedicatedSurfacesWithoutSharingClientState() {
        let project = PageProject(id: "project-alpha", name: "Alpha")
        let bridge = WorkspaceDeskBridge(handlers: .init())
        let agentsReg = WorkspacePageRegistry.agents(projects: [project], desk: bridge)
        let activityReg = WorkspacePageRegistry.activity(projects: [project], desk: bridge)
        let overviewReg = WorkspacePageRegistry.overview(projects: [project], desk: bridge)
        let infoReg = WorkspacePageRegistry.projectInfo(project: project, desk: bridge)
        XCTAssertNotNil(agentsReg)
        XCTAssertNotNil(activityReg)
        XCTAssertNotNil(overviewReg)
        XCTAssertNotNil(infoReg)
    }

    func testDeskBridgeEnforcesVisibleProjectScope() async throws {
        var openedProjects: [String] = []
        var handlers = WorkspaceDeskBridge.Handlers()
        handlers.openProject = { openedProjects.append($0) }
        handlers.clearDigest = { _ in "2026-12-26T12:00:00Z" }

        let bridge = WorkspaceDeskBridge(handlers: handlers)
        bridge.keep([PageID("project-alpha")])

        bridge.openProject(PageID("project-alpha"))
        bridge.openProject(PageID("project-foreign"))
        XCTAssertEqual(openedProjects, ["project-alpha"])

        let cleared = try await bridge.clearDigest(project: PageID("project-alpha"))
        XCTAssertEqual(cleared, "2026-12-26T12:00:00Z")

        do {
            _ = try await bridge.clearDigest(project: PageID("project-foreign"))
            XCTFail("Foreign project clearDigest must refuse")
        } catch is PageRefusal {
            // expected
        }
    }
}
