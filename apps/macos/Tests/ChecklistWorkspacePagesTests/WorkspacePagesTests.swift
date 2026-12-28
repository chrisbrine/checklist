@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspacePages
import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class WorkspacePagesTests: XCTestCase {
    func testAllFourReadersIgnoreLegacySelectorsAndLeaveOnlyTheirOwnWindow() throws {
        let suite = "checklist.test.workspace-pages.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let window = UUID()
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let names = ["agents", "activity", "overview", "project_info"]
        for (index, name) in names.enumerated() {
            defaults.set(index.isMultiple(of: 2), forKey: "workspace.page.\(name).\(window.uuidString).shared")
        }
        let fresh = WorkspacePagePreferences(window: nil, defaults: defaults)
        let upgraded = WorkspacePagePreferences(window: window, defaults: defaults)
        let pages = [upgraded.agents, upgraded.activity, upgraded.overview, upgraded.projectInfo]
        let primary = [fresh.agents, fresh.activity, fresh.overview, fresh.projectInfo]
        for (name, page) in zip(names, pages) {
            XCTAssertNil(defaults.object(forKey: "workspace.page.\(name).\(window.uuidString).shared"))
            page.place.keep(name, project: "p", client: fixture.client)
        }
        for (name, page) in zip(names, primary) {
            XCTAssertEqual(page.place.note(project: "p", client: fixture.client), "")
            page.place.keep(name, project: "p", client: fixture.client)
        }
        upgraded.leaveAll()
        for page in pages { XCTAssertEqual(page.place.note(project: "p", client: fixture.client), "") }
        for (name, page) in zip(names, primary) {
            XCTAssertEqual(page.place.note(project: "p", client: fixture.client), name)
        }
    }

    func testRegistryCreatesDedicatedSurfacesWithoutSharingClientState() throws {
        let project = PageProject(id: "project-alpha", name: "Alpha")
        let bridge = WorkspaceDeskBridge(handlers: .init())
        let readers: [WorkspaceReader] = [.overview, .agents, .activity, .projectInfo(project)]
        XCTAssertEqual(readers.map(\.hasSearch), [true, false, true, false])
        for page in readers {
            let registry = page.registry(projects: [project], desk: bridge, selected: project.id)
            let make = try XCTUnwrap(registry.page(page.name))
            let surface = make(ArchiveReader())
            XCTAssertEqual(surface.title, page.title)
            XCTAssertEqual(surface.projects, [project])
            XCTAssertTrue(surface.capabilities.contains("place"))
            XCTAssertFalse(surface.capabilities.contains("native_page"))
            XCTAssertFalse(surface === make(ArchiveReader()))
            if case .projectInfo = page {
                XCTAssertEqual(surface.start, ["tab": "info", "project": project.id])
            } else {
                XCTAssertEqual(surface.start["surface"], page.name)
            }
            if case .activity = page { XCTAssertEqual(surface.start["activity_project"], project.id) }
            for other in readers where other.name != page.name { XCTAssertNil(registry.page(other.name)) }
        }
    }

    func testDeskBridgeEnforcesVisibleProjectScope() async throws {
        var openedProjects: [String] = []
        var handlers = WorkspaceDeskBridge.Handlers()
        handlers.openProject = { openedProjects.append($0) }

        let bridge = WorkspaceDeskBridge(handlers: handlers)
        bridge.keep([PageID("project-alpha")])

        bridge.openProject(PageID("project-alpha"))
        bridge.openProject(PageID("project-foreign"))
        XCTAssertEqual(openedProjects, ["project-alpha"])

        let desk: any OverviewDesk = bridge
        for project in [nil, PageID("project-alpha"), PageID("project-foreign")] {
            do {
                _ = try await desk.digestKey(project: project)
                XCTFail("A disconnected window has no digest scope")
            } catch is PageRefusal {}
        }
        let sheets = await bridge.sheets()
        XCTAssertTrue(sheets.isEmpty)
    }
}
