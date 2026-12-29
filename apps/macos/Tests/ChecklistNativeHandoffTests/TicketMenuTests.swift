import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTransport
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow

@MainActor
final class TicketMenuTests: XCTestCase {
    private func window() throws -> WorkspaceWindowState {
        let suite = "TicketMenuTests.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: suite) }
        return WorkspaceWindowState(windowID: nil, preferences: defaults)
    }

    func testSharedMenuMovesBothWaysAndBackRestoresLinkedDetailFirst() throws {
        let state = try window(), page = PageCommands(hasSearch: true)
        let watcher = state.watcher
        XCTAssertNil(state.ticketMove(page: nil))
        let move = try XCTUnwrap(state.ticketMove(page: page))
        move(1)
        move(-1)
        watcher.expandedTriages = [WatchID("p", "g")]
        let shared = try XCTUnwrap(state.ticketMove(page: page))
        shared(-1)
        shared(1)
        XCTAssertEqual(page.waiting.map { $0.call }, [.move, .move, .move, .move])
        XCTAssertEqual(page.waiting.map { $0.json }, ["1", "-1", "-1", "1"])
        XCTAssertNil(watcher.navigation.current)

        XCTAssertNil(state.ticketMove(page: nil))
        watcher.open(.ticket(WatchID("p", "second")))
        watcher.open(.project(WatchID("p", "p")))
        XCTAssertNil(state.ticketMove(page: page))
        state.back(on: page)
        XCTAssertEqual(watcher.navigation.current?.destination, .ticket(WatchID("p", "second")))
        XCTAssertEqual(page.waiting.count, 4)
    }

    func testBackUsesThePageHistoryInBothTabsAndMoveStaysInTickets() throws {
        let state = try window(), page = PageCommands(hasSearch: true)
        state.back(on: page)
        state.watcher.tab = .epics
        XCTAssertNil(state.ticketMove(page: page))
        state.back(on: page)
        XCTAssertEqual(page.waiting.map { $0.call }, [.back, .back])
        state.watcher.tab = .tickets
        state.watcher.selectedProject = WatchID("p", "p")
        state.mediaProject = "p".opaqueID
        XCTAssertNil(state.ticketMove(page: page))
        state.back(on: page)
        state.mediaProject = nil
        state.destination = .needsYou
        XCTAssertNil(state.ticketMove(page: page))
        state.back(on: page)
        XCTAssertEqual(page.waiting.count, 2)
    }
}
