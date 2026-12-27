import ChecklistSharedWeb
import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
private final class SpySummaryDesk: OverviewDesk, ProjectInfoDesk {
    var kept: Set<PageID> = []
    var clearedProjects: [PageID?] = []
    var settingsProjects: [PageID] = []

    func keep(_ projects: Set<PageID>) { kept = projects }
    func reread() {}
    func openProject(_ project: PageID) { _ = project }
    func openTicket(_ ticket: PageID, in project: PageID) { _ = (ticket, project) }
    func openInbox(project: PageID?, kind: String?, id: PageID?) { _ = (project, kind, id) }
    func openSettings(project: PageID) { settingsProjects.append(project) }
    func clearDigest(project: PageID?) async throws -> String {
        clearedProjects.append(project)
        return "2026-12-26T15:00:00Z"
    }
    func offer(_ title: String, action: @escaping @MainActor () -> Void) { _ = (title, action) }
}

@MainActor
final class WorkspaceSummarySurfaceTests: XCTestCase {
    func testISOInstantValidationAcceptsUTCAndRejectsMalformedTimestamps() {
        XCTAssertTrue(SummaryReads.validISOInstant("2026-12-26T00:00:00Z"))
        XCTAssertTrue(SummaryReads.validISOInstant("2026-12-26T15:30:45.123Z"))
        XCTAssertFalse(SummaryReads.validISOInstant("2026-12-26"))
        XCTAssertFalse(SummaryReads.validISOInstant("2026-12-26T00:00:00+00:00"))
        XCTAssertFalse(SummaryReads.validISOInstant("not-a-dateZ"))
    }

    func testOverviewSurfaceConfiguresClosedRoutesAndCursors() async {
        let desk = SpySummaryDesk()
        let surface = OverviewSurface(projects: [PageProject(id: "p1", name: "One")], desk: desk)
        await surface.prepare()

        XCTAssertEqual(surface.start, ["surface": "overview"])
        XCTAssertEqual(surface.routes.count, 3)
        XCTAssertEqual(surface.cursorNames, ["next_cursor": "cursor", "previous_cursor": "cursor"])
        XCTAssertEqual(desk.kept, [PageID("p1")])
        XCTAssertTrue(surface.capabilities.contains("clear_digest"))
    }

    func testProjectInfoSurfacePinsToSelectedProjectAndRejectsForeignScope() async {
        let desk = SpySummaryDesk()
        let project = PageProject(id: "p1", name: "One")
        let surface = ProjectInfoSurface(project: project, desk: desk)
        await surface.prepare()

        XCTAssertEqual(surface.start, ["project": "p1", "tab": "info"])
        XCTAssertEqual(surface.routes.count, 3)
        XCTAssertEqual(desk.kept, [PageID("p1")])

        surface.scope(to: [PageProject(id: "p2", name: "Two")])
        XCTAssertTrue(surface.projects.isEmpty)
        XCTAssertTrue(desk.kept.isEmpty)
    }
}
