@testable import ChecklistOverview
import ChecklistTransport
import ChecklistWatchCore
import XCTest

@MainActor
final class OverviewProjectOrderTests: XCTestCase {
    func testPreviewAndFocusedPagesKeepServerOrderAndWatcherLabels() throws {
        let ranked = (1...51).map { "p\($0)" }
        let roster = try ranked.reversed().map { id in
            try XCTUnwrap(WatchRow(.object([
                "id": .string(id), "project_id": .string(id), "name": .string("Local \(id)")
            ])))
        }
        let expected = Array(roster.reversed())
        for size in [20, 50] {
            let page = try counts(Array(ranked.prefix(size)), total: 51)
            XCTAssertEqual(cards(roster, page), Array(expected.prefix(size)))
        }
        let last = try counts(["p51"], total: 51, previous: true)
        XCTAssertEqual(cards(roster, last), [expected[50]])
    }

    func testTiedCountsDoNotResortOrRestoreAnInaccessibleProject() throws {
        let roster = try ["p2", "p10", "p3"].map { id in
            try XCTUnwrap(WatchRow(.object([
                "id": .string(id), "project_id": .string(id), "name": .string("Same")
            ])))
        }
        let page = try counts(["p3", "p2", "p10"], total: 3)
        XCTAssertEqual(cards(roster, page), [roster[2], roster[0], roster[1]])
        let remaining = [roster[1], roster[2]]
        XCTAssertEqual(cards(remaining, page), [roster[2], roster[1]])
        XCTAssertEqual(cards(remaining, nil), remaining)
        XCTAssertTrue(cards(remaining, try counts([], total: 0)).isEmpty)
        XCTAssertTrue(cards([], page).isEmpty)
    }

    private func cards(_ projects: [WatchRow], _ page: DashboardWorkspacePage?) -> [WatchRow] {
        OverviewProjectCards(projects: projects, counts: page, open: { _ in }).visibleProjects
    }

    private func counts(_ ids: [String], total: Int64, previous: Bool = false) throws -> DashboardWorkspacePage {
        let rows = ids.map { id in
            WatchValue.object(["id": .string(id), "project_id": .string(id),
                               "ticket_count": .integer(id == "p1" ? 3 : 0)])
        }
        let more = !previous && rows.count < total
        let value = WatchValue.object([
            "workspace_version": .integer(1), "surface": .string("project_counts"),
            "rows": .array(rows), "total": .integer(total), "has_more": .boolean(more),
            "next_cursor": more ? .string("next") : .null, "previous_cursor": previous ? .string("back") : .null
        ])
        return try DashboardWorkspacePage(value, surface: "project_counts", allowed: Set(ids.map(\.opaqueID)))
    }
}
