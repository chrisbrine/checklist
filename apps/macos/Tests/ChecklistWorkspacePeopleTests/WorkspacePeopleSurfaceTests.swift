import ChecklistSharedWeb
import ChecklistWorkspacePeople
import Foundation
import XCTest

@MainActor
private final class SpyPeopleDesk: PeopleDesk, ActivityDesk {
    var kept: Set<PageID> = []
    var openedProjects: [PageID] = []
    var openedTickets: [(PageID, PageID)] = []
    var openedTriages: [(PageID, PageID)] = []
    var offeredTitles: [String] = []

    func sheets() async -> Set<String> { ["send_note"] }
    func keep(_ projects: Set<PageID>) { kept = projects }
    func reread() {}
    func openProject(_ project: PageID) { openedProjects.append(project) }
    func openTicket(_ ticket: PageID, in project: PageID) { openedTickets.append((project, ticket)) }
    func openTriage(_ triage: PageID, in project: PageID) { openedTriages.append((project, triage)) }
    func openWork(session: PageID, in project: PageID) { _ = (session, project) }
    func openSheet(_ sheet: String, project: PageID?, machine: PageID?, session: PageID?) {
        _ = (sheet, project, machine, session)
    }
    func offer(_ title: String, action: @escaping @MainActor () -> Void) {
        offeredTitles.append(title)
        _ = action
    }
}

@MainActor
final class WorkspacePeopleSurfaceTests: XCTestCase {
    func testAgentsSurfaceDeclaresClosedRoutesAndNoFiles() async {
        let desk = SpyPeopleDesk()
        let surface = AgentsSurface(projects: [PageProject(id: "project-a", name: "A")], desk: desk)
        XCTAssertFalse(surface.capabilities.contains("native_sheet"))
        await surface.prepare()

        XCTAssertEqual(surface.start, ["surface": "agents"])
        XCTAssertEqual(surface.routes.count, 4)
        XCTAssertTrue(surface.capabilities.contains("open_project"))
        XCTAssertTrue(surface.capabilities.contains("open_ticket"))
        XCTAssertTrue(surface.capabilities.contains("native_sheet"))
        XCTAssertEqual(surface.cursorNames, ["next_cursor": "cursor"])
        XCTAssertEqual(desk.kept, [PageID("project-a")])
    }

    func testActivitySurfaceClassesCoverHistoryTicketsAndReceived() {
        let desk = SpyPeopleDesk()
        let surface = ActivitySurface(projects: [PageProject(id: "project-a", name: "A")], desk: desk)
        XCTAssertEqual(surface.start, ["surface": "activity"])
        XCTAssertEqual(surface.routes.count, 1)
        XCTAssertEqual(surface.cursorNames, ["next_cursor": "cursor", "previous_cursor": "cursor"])
        XCTAssertEqual(
            PeopleReads.activityClasses(family: "ticket", kind: "updated"),
            ["history", "tickets", "received"]
        )
        XCTAssertEqual(PeopleReads.activityClasses(family: "policy", kind: "updated"), [])
    }

    func testScopePruningDropsRevokedProjectsImmediately() {
        let desk = SpyPeopleDesk()
        let surface = AgentsSurface(
            projects: [PageProject(id: "p1", name: "One"), PageProject(id: "p2", name: "Two")],
            desk: desk
        )
        surface.scope(to: [PageProject(id: "p1", name: "One")])
        XCTAssertEqual(surface.projects.map(\.id), ["p1"])
        XCTAssertEqual(desk.kept, [PageID("p1")])
    }
}
