@testable import ChecklistApp
@testable import ChecklistTransport
import ChecklistWatchCore
import Foundation
import XCTest

/// CL-734: ticket rows show the active attempt's resource wait and progress preview.
final class ActiveAttemptRowTests: XCTestCase {
    private func row(_ fields: [String: WatchValue]) throws -> WatchRow {
        let base: [String: WatchValue] = [
            "id": .string("ticket"), "project_id": .string("p"), "key": .string("CL-1"),
            "title": .string("Ticket"), "status_name": .string("In progress"), "status_category": .string("active"),
        ]
        return try XCTUnwrap(WatchRow(.object(base.merging(fields) { _, value in value })))
    }

    func testPresentWaitAndProgressAreTrimmedAndSpokenTogether() throws {
        let row = try row([
            "waiting_for_resource": .string(" capture window "), "active_progress": .string("Building the warm tree"),
            "active_progress_truncated": .boolean(false),
        ])
        let active = try XCTUnwrap(row.activeAttempt)
        XCTAssertEqual(active.wait, "capture window")
        XCTAssertEqual(active.progress, "Building the warm tree")
        XCTAssertEqual(active.accessibilityLabel, "Waiting for capture window. Progress: Building the warm tree")
    }

    func testTruncatedProgressEndsWithAnEllipsis() throws {
        let preview = String(repeating: "é", count: 200)
        let row = try row(["active_progress": .string(preview), "active_progress_truncated": .boolean(true)])
        XCTAssertEqual(row.activeAttempt?.progress, preview + "…")
        XCTAssertNil(row.activeAttempt?.wait)
    }

    func testAClearedWaitKeepsTheUpdatedProgress() throws {
        let row = try row([
            "waiting_for_resource": .null, "active_progress": .string("Captured; running checks"),
            "active_progress_truncated": .boolean(false),
        ])
        XCTAssertEqual(row.activeAttempt, ActiveAttemptText(.object(["active_progress": .string("Captured; running checks")])))
        XCTAssertEqual(row.activeAttempt?.accessibilityLabel, "Progress: Captured; running checks")
    }

    func testAnEndedOrBlankAttemptShowsNoIndicator() throws {
        XCTAssertNil(try row([:]).activeAttempt)
        XCTAssertNil(try row(["waiting_for_resource": .null, "active_progress": .null]).activeAttempt)
        let blank = try row([
            "waiting_for_resource": .string("  "), "active_progress": .string("\n"),
            "active_progress_truncated": .boolean(true),
        ])
        XCTAssertNil(blank.activeAttempt)
        XCTAssertNil(try row(["waiting_for_resource": .integer(3)]).activeAttempt)
    }

    func testAnExplicitStatusReasonStaysBesideTheActiveAttempt() throws {
        let reason: WatchValue = .object(["text": .string("Waiting on the owner's answer"), "actor": .string("agent")])
        let both = try row(["status_reason": reason, "waiting_for_resource": .string("capture window")])
        XCTAssertEqual(both.statusReason, "Waiting on the owner's answer")
        XCTAssertEqual(both.activeAttempt?.wait, "capture window")
        XCTAssertEqual(try row(["status_reason": reason]).statusReason, "Waiting on the owner's answer")
        XCTAssertNil(try row(["status_reason": reason]).activeAttempt)
        XCTAssertNil(try row(["waiting_for_resource": .string("capture window")]).statusReason)
    }
}
