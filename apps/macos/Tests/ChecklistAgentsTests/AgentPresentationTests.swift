import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistApp
import ChecklistOverview
import ChecklistTransport

@MainActor
final class AgentPresentationTests: XCTestCase {
    func testLocalCalendarLabelsAndFullDateTooltips() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try XCTUnwrap(TimeZone(secondsFromGMT: -8 * 3600))
        let dates = AgentDates(calendar: calendar)
        let now = try XCTUnwrap(AgentWireTime.date("2026-12-07T22:00:00Z"))
        let today = try XCTUnwrap(dates.format("2026-12-07T16:42:00.000Z", now: now))
        XCTAssertEqual(today.short, "Today 8:42 AM")
        XCTAssertTrue(today.full.contains("December 7, 2026"))
        XCTAssertTrue(today.full.contains("8:42:00 AM"))
        XCTAssertEqual(dates.format("2026-12-06T23:10:00Z", now: now)?.short, "Yesterday 3:10 PM")
        XCTAssertEqual(dates.format("2026-12-05T23:10:00Z", now: now)?.short, "Dec 5, 3:10 PM")
        XCTAssertEqual(dates.format("2026-12-07T06:00:00Z", now: now)?.short, "Yesterday 10:00 PM")
        XCTAssertNil(dates.format("not a date", now: now))
        XCTAssertNil(dates.format(nil, now: now))
    }

    func testPhysicalComputerActionIdentityRejectsDerivedAndLegacyTargets() throws {
        let id = "ab000000-0000-4000-8000-000000000011"
        let named = try AgentRosterComputer(wire(["computer_id": id, "name": "Desk", "name_source": "reported"]))
        XCTAssertEqual(named.physicalComputerID, id)
        let upper = try AgentRosterComputer(wire(["computer_id": id.uppercased(), "name_source": "reported"]))
        XCTAssertNil(upper.physicalComputerID)
        let derived = try AgentRosterComputer(wire(["computer_id": "legacy:hash", "name": "ab12cd34ef56", "name_source": "derived"]))
        XCTAssertEqual(derived.label, "ab12cd34ef56")
        XCTAssertNil(derived.nameHelp)
        XCTAssertNil(derived.physicalComputerID)
        let legacy = try AgentRosterComputer(wire(["machine_id": id, "label": "Computer"]))
        XCTAssertEqual(legacy.label, "Unnamed computer")
        XCTAssertEqual(legacy.nameHelp, "ab000000…00000011")
        XCTAssertNil(legacy.physicalComputerID)
    }

    func testWorkRoleLineSeparatesClaimAndStatementAndHandlesMissingRoles() throws {
        let item = ["kind": "triage", "id": "plan", "key": "Release", "title": "Release", "status": "active"]
        for claimed in [false, true] {
            for stated in [false, true] {
                var row: [String: Any] = item
                if claimed { row["role"] = "orchestrator" }
                if stated { row["stated_role"] = ["role": "planner"] }
                let work = try XCTUnwrap(AgentWorkItem(wire(row), project: "p"))
                XCTAssertEqual(work.role, claimed ? "orchestrator" : nil)
                XCTAssertEqual(work.statedRole?.role, stated ? "planner" : nil)
            }
        }
    }
}
