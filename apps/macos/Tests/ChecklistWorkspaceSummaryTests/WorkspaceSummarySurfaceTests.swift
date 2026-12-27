import ChecklistSharedWeb
import ChecklistWorkspaceSummary
import Foundation
import XCTest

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
        XCTAssertTrue(Set(["begin_digest", "advance_digest", "clear_digest"]).isSubset(of: surface.capabilities))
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
