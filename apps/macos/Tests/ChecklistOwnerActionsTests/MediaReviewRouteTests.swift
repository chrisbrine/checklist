import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-811: pending takes live in Media review, and the decision button says what still blocks it.
@MainActor
final class MediaReviewRouteTests: XCTestCase {
    func testMediaReviewLandsOnTheRoundThatWaitsForTheOwner() throws {
        let one = [try MediaRow(wire(["id": "a"]))]
        let two = one + [try MediaRow(wire(["id": "b"]))]
        let open = MediaRoundLanding(opening: true, state: .open, rows: one, more: false)
        XCTAssertNil(open.state)
        XCTAssertEqual(open.round, "a")
        XCTAssertEqual(MediaRoundLanding(opening: true, state: .open, rows: [], more: false).state, .draft)
        XCTAssertNil(MediaRoundLanding(opening: false, state: .open, rows: [], more: false).state)
        XCTAssertNil(MediaRoundLanding(opening: true, state: .open, rows: two, more: false).round)
        XCTAssertNil(MediaRoundLanding(opening: true, state: .open, rows: one, more: true).round)
    }

    func testMediaAlertOpensMediaReviewInsteadOfNeedsYou() throws {
        let preferences = try XCTUnwrap(UserDefaults(suiteName: "media-route-\(UUID().uuidString)"))
        let state = WorkspaceWindowState(windowID: nil, preferences: preferences)
        state.destination = .needsYou
        state.openInbox(project: "p", kind: "media", id: "take")
        XCTAssertEqual(state.destination, .tickets)
        XCTAssertTrue(state.reviewsMedia)
        XCTAssertNil(state.inboxLink)
        state.openInbox(project: "p", kind: "request", id: "ask")
        XCTAssertEqual(state.destination, .needsYou)
        XCTAssertFalse(state.reviewsMedia)
    }

    func testDecisionNamesEachMissingStepUntilItCanBeSigned() async throws {
        let model = MediaFixture([])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let review = try await MediaReview.read(fixture.client, entry: InboxEntry(wire(mediaEntry())))
            let all = Set(review.evidence)
            func step(_ inspected: Set<MediaOriginal>, _ disposition: String, note: String = "") -> String? {
                MediaDecisionStep.decision(review, inspected: inspected, disposition: disposition, note: note, winner: "")
            }
            XCTAssertEqual(step([], "accepted"), "Open each original above first: proof.txt.")
            XCTAssertEqual(step(all, ""), "Choose a disposition.")
            XCTAssertEqual(step(all, "changes_requested", note: "  "), "Add a decision note.")
            XCTAssertNil(step(all, "changes_requested", note: "Slower cast"))
            XCTAssertNil(step(all, "accepted"))
        }
    }
}
