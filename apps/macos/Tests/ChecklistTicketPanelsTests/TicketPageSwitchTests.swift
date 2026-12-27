import ChecklistListOptions
import ChecklistTicketIntents
import ChecklistTicketPages
import ChecklistWatchCore
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTestViews

@MainActor
final class TicketPageSwitchTests: XCTestCase {
    private func freshDefaults() throws -> UserDefaults {
        let name = "org.checklist.tickets.switch.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: name) }
        return defaults
    }

    func testSwitchesDefaultToNativeAndAreIndependentPerPageAndPerWindow() throws {
        let defaults = try freshDefaults()
        let primary = TicketPagePreferences(window: nil, defaults: defaults)
        let secondWindow = TicketPagePreferences(window: UUID(), defaults: defaults)

        XCTAssertFalse(primary.tickets.shared)
        XCTAssertFalse(primary.epics.shared)
        XCTAssertFalse(primary.anyShared)

        primary.tickets.shared = true
        XCTAssertTrue(TicketPagePreferences(window: nil, defaults: defaults).tickets.shared)
        XCTAssertFalse(primary.epics.shared, "Tickets switch must not toggle Epics")
        XCTAssertFalse(secondWindow.tickets.shared, "Window switches must be independent")
        XCTAssertFalse(PagePreference(window: nil, defaults: defaults, page: "media").shared,
                       "Media review switch stays independent")

        primary.tickets.fallback(.terminated)
        XCTAssertFalse(primary.tickets.shared)
        XCTAssertTrue(primary.tickets.reason?.contains("stopped responding") == true)
    }

    func testZeroWebViewCreatedWhenAllSwitchesAreNative() throws {
        let defaults = try freshDefaults()
        let prefs = TicketPagePreferences(window: nil, defaults: defaults)
        let watcher = WatchModel()
        let view = HostedView(
            SharedTicketsView(watcher: watcher, preferences: prefs, events: DesktopEvents()) {
                Text("Native tickets view")
            },
            size: CGSize(width: 800, height: 600)
        )
        defer { view.close() }
        XCTAssertTrue(view.views(WKWebView.self).isEmpty, "With all switches on Native no WKWebView may exist")
        XCTAssertFalse(watcher.suppressListingReads)
    }

    func testWatchTicketWindowRoundTripsQueryAndOpenedRecords() {
        let watcher = WatchModel()
        let window = WatchTicketWindow(watcher: watcher)
        var query = TicketQuery(project: TicketID("p"), search: "urgent", surface: .trash)
        query.status = TicketID("blocked")
        query.grouping = .epic
        query.order = .priority
        query.tagIDs = [TicketID("tag-1")]
        query.tagMode = .all
        window.remember(query, opened: [OpenedRecord(project: TicketID("p"), id: TicketID("t1"), kind: .ticket)])

        XCTAssertEqual(watcher.query.project, "p")
        XCTAssertEqual(watcher.query.text, "urgent")
        XCTAssertEqual(watcher.query.surface, .trash)
        XCTAssertEqual(watcher.query.grouping, .epic)
        XCTAssertEqual(watcher.query.order, .priority)
        XCTAssertEqual(watcher.query.tagIDs, ["tag-1"])
        XCTAssertEqual(window.query, query)
        XCTAssertEqual(window.opened, [OpenedRecord(project: TicketID("p"), id: TicketID("t1"), kind: .ticket)])
    }
}
