import XCTest
@testable import ChecklistApp
@testable import ChecklistSharedWeb
@testable import ChecklistTransport
@testable import ChecklistWatchCore

@MainActor
final class TicketMenuTests: XCTestCase {
    private func window() throws -> WorkspaceWindowState {
        let suite = "TicketMenuTests.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: suite) }
        return WorkspaceWindowState(windowID: nil, preferences: defaults)
    }

    func testSharedMenuMovesBothWaysWithoutNativeRowsAndIgnoresStaleNativeOrder() throws {
        let state = try window(), page = PageCommands(hasSearch: true)
        let watcher = state.watcher
        watcher.suppressListingReads = true
        XCTAssertNil(watcher.tickets.value)
        XCTAssertNil(state.ticketMove(page: nil))
        let move = try XCTUnwrap(state.ticketMove(page: page))
        move(1)
        move(-1)
        watcher.tickets = .loaded(try reversePage())
        watcher.expandedTriages = [WatchID("p", "g")]
        XCTAssertEqual(watcher.tickets.value?.tasks.map(\.id.id), ["second", "first"])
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

    private func reversePage() throws -> WatchTicketPage {
        let rows: [WatchValue] = ["second", "first"].map {
            .object(["id": .string($0), "status_category": .string("active")])
        }
        let group: WatchValue = .object(["id": .string("g"), "page_member_ids": .array([.string("second")])])
        let data: WatchValue = .object(["schema_version": .integer(1), "tickets_page": .object([
            "tasks": .array(rows), "triages": .array([group]), "ordinary_ids": .array([.string("first")]),
            "matched_count": .integer(2), "scoped_count": .integer(2),
        ])])
        return try WatchTicketPage(data, project: "p", excluding: [])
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
