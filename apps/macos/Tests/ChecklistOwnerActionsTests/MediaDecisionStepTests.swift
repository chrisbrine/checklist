@testable import ChecklistTestFixtures
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-814: the decision form and `MediaReview.decision` must refuse the same choices.
@MainActor
final class MediaDecisionStepTests: XCTestCase {
    func testDecisionNamesEachMissingStepUntilItCanBeSigned() async throws {
        try await withReview(candidates: ["candidate-1"]) { review, _ in
            func step(_ disposition: String, note: String = "", inspected: Bool = true) -> String? {
                MediaDecisionStep.decision(review, inspected: inspected ? Set(review.evidence) : [],
                                           choice: .init(disposition: disposition, note: note, winner: nil))
            }
            XCTAssertEqual(step("accepted", inspected: false), "Open each original above first: proof.txt.")
            XCTAssertEqual(step(""), "Choose a disposition.")
            XCTAssertEqual(step("excluded"), "This item does not allow “Excluded”.")
            XCTAssertEqual(step("changes_requested", note: "  "), "Add a decision note.")
            XCTAssertNil(step("changes_requested", note: "Slower cast"))
            XCTAssertNil(step("accepted"))
        }
    }

    func testAnOversizedNoteIsNamedBeforeSigning() async throws {
        try await withReview(candidates: ["candidate-1"]) { review, _ in
            func step(_ note: String) -> String? {
                MediaDecisionStep.decision(review, inspected: Set(review.evidence),
                                           choice: .init(disposition: "needs_look", note: note, winner: nil))
            }
            let limit = 4_000.formatted()
            XCTAssertNil(step(" " + String(repeating: "é", count: 4_000) + "\n"))
            XCTAssertEqual(step(String(repeating: "é", count: 4_001)),
                           "Shorten the decision note to \(limit) characters. It has \(4_001.formatted()).")
            let bytes = String(repeating: "a", count: 16_001)
            XCTAssertEqual(step(bytes), "Shorten the decision note to \(limit) characters. It has \(16_001.formatted()).")
        }
        XCTAssertEqual(MediaDecisionStep.direction(" \n"), "Add a direction.")
        XCTAssertNil(MediaDecisionStep.direction(" " + String(repeating: "é", count: 16_000)))
        XCTAssertEqual(MediaDecisionStep.direction(String(repeating: "é", count: 16_001)),
                       "Shorten the direction to \(16_000.formatted()) characters. It has \(16_001.formatted()).")
    }

    func testApproveNamesTheCandidateProblem() async throws {
        let expected = [
            [String](): "This item has no candidate to approve. Choose another disposition.",
            ["one", "two"]: "Choose the approved candidate.",
        ]
        for (candidates, step) in expected {
            try await withReview(candidates: candidates) { review, _ in
                for winner in [nil, "stranger"] {
                    let choice = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: winner)
                    XCTAssertEqual(MediaDecisionStep.decision(review, inspected: Set(review.evidence), choice: choice), step)
                }
            }
        }
    }

    func testFormAndSigningAgreeOnEveryChoice() async throws {
        var signed = 0
        for candidates in [[], ["one"], ["one", "two"]] {
            try await withReview(candidates: candidates) { signed += assertAgreement($0, client: $1) }
            try await withReview(candidates: candidates, flags: [.showAttention]) { XCTAssertEqual(assertAgreement($0, client: $1), 0) }
            try await withReview(candidates: candidates, published: false) { XCTAssertEqual(assertAgreement($0, client: $1), 0) }
        }
        // Notes: 5 of 7 fit, and 3 of those are not blank. Winners: 3. Approvals: none, 2 of 3 and 1 of 3 winners.
        XCTAssertEqual(signed, 3 * 3 * (5 + 3) + 5 * (0 + 2 + 1))
    }

    /// Returns how many choices could be signed.
    private func assertAgreement(_ review: MediaReview, client: ChecklistClient) -> Int {
        let attempts = Self.choices.flatMap { choice in [(choice, false), (choice, true)] }
        return attempts.count { choice, inspected in
            let step = MediaDecisionStep.decision(review, inspected: inspected ? Set(review.evidence) : [], choice: choice)
            let action = try? choice.action(review: review, inspected: inspected ? review.inspection : nil, client: client)
            XCTAssertEqual(step == nil, action != nil, "\(review.state) \(review.candidates) \(choice.disposition) " +
                "\(choice.note.count) \(choice.winner ?? "none") \(inspected): \(step ?? "no step")")
            return action != nil
        }
    }

    private static var choices: [MediaDecisionConfirmation] {
        let notes = ["", " \n", "Slower cast", String(repeating: "a", count: 4_000), String(repeating: "a", count: 4_001),
                     " " + String(repeating: "🎣", count: 4_000) + " ", String(repeating: "a", count: 16_001)]
        return ["", "accepted", "changes_requested", "needs_look", "excluded", "withdrawn"].flatMap { disposition in
            notes.flatMap { note in
                [nil, "one", "stranger"].map { .init(disposition: disposition, note: note, winner: $0) }
            }
        }
    }

    private func withReview(candidates: [String], flags: Set<MediaFixture.Flag> = [], published: Bool = true,
                            _ test: (MediaReview, ChecklistClient) async throws -> Void) async throws {
        let model = MediaFixture(flags)
        if published { model.publicationIDs.add("already-published") }
        let fixture = try OwnerFixture { request, reply, service in
            guard request.path == "/v1/queries/media_item_get" else { return model.route(request, reply, service) }
            var item = model.item()
            var target = item["target"] as? [String: Any] ?? [:]
            target["candidate_ids"] = candidates
            item["target"] = target
            OwnerFixture.respond(reply, data: item)
            return true
        }
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(fixture.client, entry: entry, checkListedTarget: false)
            try await test(review, fixture.client)
        }
    }
}
