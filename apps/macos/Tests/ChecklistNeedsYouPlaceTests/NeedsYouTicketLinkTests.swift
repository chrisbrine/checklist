import XCTest
@testable import ChecklistTicketPages
@testable import ChecklistTransport
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow

final class NeedsYouTicketLinkTests: XCTestCase {
    @MainActor
    func testInboxLinkRestoresTicketFromEpicsRegardlessOfOldPagePreference() throws {
        let name = "ticket-link-\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let project = try XCTUnwrap(WatchRow(.object(["id": .string("p"), "project_id": .string("p")])))
        for shared in [true, false] {
            defaults.set(shared, forKey: "workspace.page.tickets.primary.shared")
            let state = WorkspaceWindowState(windowID: nil, preferences: defaults)
            let watcher = state.watcher
            watcher.projects = .loaded([project])
            watcher.selectProject(project.id)
            watcher.selectTab(.epics)
            state.openInbox(project: "p", kind: "request", id: "r")
            XCTAssertEqual(state.destination, .needsYou)
            let ticket = WatchID("p", "linked")
            state.openTicket(ticket)
            XCTAssertEqual(state.destination, .tickets)
            XCTAssertEqual(watcher.tab, .tickets)
            XCTAssertEqual(watcher.navigation.current?.destination, .ticket(ticket))
            let adapter = WatchTicketWindow(watcher: watcher, defaults: defaults)
            XCTAssertEqual(adapter.opened.last?.id.rawValue, ticket.id)
            XCTAssertEqual(adapter.query.project?.rawValue, ticket.project)
        }
    }

    @MainActor
    func testOpenMediaFromReceiptsPropagatesRoundIntoMediaReviewLink() throws {
        let name = "media-round-link-\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let project = try XCTUnwrap(WatchRow(.object(["id": .string("p"), "project_id": .string("p")])))
        let state = WorkspaceWindowState(windowID: nil, preferences: defaults)
        state.watcher.projects = .loaded([project])
        state.openInbox(project: "p", kind: "request", id: "r")
        XCTAssertEqual(state.destination, .needsYou)

        let routes = WorkspaceRoutes(state: state)
        routes.openMedia(project: "p", take: "item-0", round: "round-closed")
        XCTAssertEqual(state.destination, .tickets)
        XCTAssertEqual(state.mediaProject, "p".opaqueID)
        XCTAssertEqual(state.watcher.selectedProject, WatchID("p", "p"))
        XCTAssertEqual(state.mediaLink?.take, "item-0")
        XCTAssertEqual(state.mediaLink?.round, "round-closed")

        routes.openMedia(project: "p", take: "item-1", round: "")
        XCTAssertEqual(state.mediaLink?.take, "item-1")
        XCTAssertNil(state.mediaLink?.round)
    }
}
