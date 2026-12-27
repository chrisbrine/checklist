import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport
@testable import ChecklistWatchCore

final class NeedsYouTicketSwitchTests: XCTestCase {
    @MainActor
    func testInboxLinkFollowsTheTicketsSwitchAndRestoresTheLinkedTicket() throws {
        let name = "ticket-link-\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let state = WorkspaceWindowState(windowID: nil, preferences: defaults)
        let project = try XCTUnwrap(WatchRow(.object(["id": .string("p"), "project_id": .string("p")])))
        let watcher = state.watcher
        watcher.projects = .loaded([project])
        watcher.selectProject(project.id)
        for shared in [true, false] {
            watcher.selectTab(.epics)
            state.ticketPages.epics.shared = !shared
            state.ticketPages.tickets.shared = shared
            state.openInbox(project: "p", kind: "request", id: "r")
            XCTAssertEqual(state.destination, .needsYou)
            let ticket = WatchID("p", "linked")
            state.openTicket(ticket)
            XCTAssertEqual(state.destination, .tickets)
            XCTAssertEqual(watcher.tab, .tickets)
            XCTAssertEqual(state.ticketPages.preference(for: watcher.tab).shared, shared)
            XCTAssertEqual(watcher.navigation.current?.destination, .ticket(ticket))
            let adapter = WatchTicketWindow(watcher: watcher, defaults: defaults)
            XCTAssertEqual(adapter.opened.last?.id.rawValue, ticket.id)
            XCTAssertEqual(adapter.query.project?.rawValue, ticket.project)
        }
    }
}
