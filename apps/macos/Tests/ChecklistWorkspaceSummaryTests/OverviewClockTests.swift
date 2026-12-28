@testable import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class OverviewClockTests: XCTestCase {
    func testFutureSavedVisitClampsToTheCurrentInstantWithoutLosingPrecision() throws {
        let suite = "checklist.test.overview-clock.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let now = Date(timeIntervalSince1970: 1_798_300_000.125)
        let key = "installation.owner.all"
        defaults.set(now.addingTimeInterval(20), forKey: key)
        let visit = OverviewVisit(key: key, view: UUID(), project: nil, now: now, defaults: defaults)
        XCTAssertEqual(visit.since, now.formatted(Date.ISO8601FormatStyle(includingFractionalSeconds: true)))
        XCTAssertEqual(defaults.object(forKey: key) as? Date, now.addingTimeInterval(20))
    }
}
