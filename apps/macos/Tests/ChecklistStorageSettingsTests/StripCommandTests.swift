import ChecklistTestFixtures
@testable import ChecklistMediaTestFixtures
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

extension SharedDeskTests {
    func testAlternateKeepsDismissalAndCandidateSwap() async throws {
        let take = MediaPageNetwork.Take(suggestion: ("needs_look", "Check the edges"), files: [("take", "first.png"), ("take", "second.png")], isPair: true)
        let network = try await MediaPageNetwork([take])
        network.alternatives.add(.init(item: 0, id: "second", disposition: "accepted", note: "Clear edges", winner: "candidate-0-b"))
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession()
            defer { session.clear() }
            let card = try await open(session, fixture.client, 0)
            let client = card.client
            XCTAssertEqual(card.advice.count, 2)
            let review = try XCTUnwrap(card.review)
            let flag = try XCTUnwrap(card.shown)
            let fields = ["round_id": WatchValue.string("round"), "suggestion_id": .string(flag.id)]
            try compare(flag.dismissal(review, client), OwnerAction("media_suggestion_dismiss", project: "p", subject: flag.id, fields: fields) {})
            let old = try XCTUnwrap(card.snapshot), oldKeep = try XCTUnwrap(card.keep)
            card.cycle(1)
            let keep = try XCTUnwrap(card.keep)
            XCTAssertEqual(keep.suggestion, "second")
            XCTAssertEqual(keep.note, "Clear edges")
            XCTAssertEqual(keep.winner, "candidate-0-b")
            XCTAssertEqual(card.own("accepted", winner: "candidate-0").note, "")
            let adopt = try keep.action(review: review, inspected: review.inspection, client: client)
            var expected = review.fence.fields
            expected["suggestion_id"] = .string("second")
            try compare(adopt, OwnerAction("media_adopt_suggestion", project: "p", subject: "item-0", fields: expected) {})
            XCTAssertThrowsError(try card.shown?.dismissal(review, client))
            card.press(.decide(oldKeep), displayed: old)
            card.press(.decide(oldKeep), displayed: try XCTUnwrap(card.snapshot))
            XCTAssertFalse(card.state.isBusy)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testPublishAndWithdrawalArguments() async throws {
        let network = try await MediaPageNetwork([.init()])
        try await withCard(network) { _, review, client in
            let value = try wire(["origin": "human_ui", "disposition": "accepted"])
            let item = replacing(review.item, "decision", value)
            let decided = try MediaReview.of(review.entry, round: review.round, item: item, checkListedTarget: false)
            var fields = try MediaRoundFence(header: review.round).manifest()
            fields["items"] = review.fence["items"]
            try compare(decided.withdrawal(client), OwnerAction("media_decision_withdraw", project: "p", subject: "item-0", fields: fields) {})
            XCTAssertThrowsError(try review.withdrawal(client))
            try publication(review, client)
        }
    }

    private func publication(_ open: MediaReview, _ client: ChecklistClient) throws {
        let header = replacing(replacing(open.round, "state", .string("draft")), "manifest", .null)
        let review = try MediaReview.of(open.entry, round: header, item: open.item, checkListedTarget: false)
        let tuple = try XCTUnwrap(review.fence["items"].array.first)
        let plan = try MediaPublication(round: review.roundID, revision: review.roundRevision,
                                        contextToken: review.contextToken, items: [MediaSelection(tuple)])
        let publish = try plan.action(review: review, client: client, inspected: review.inspection)
        var fields = review.fence.fields
        fields["manifest_id"] = nil
        fields["manifest_digest"] = nil
        try compare(publish, OwnerAction("media_round_publish", project: "p", subject: "round", fields: fields) {})
        XCTAssertThrowsError(try plan.action(review: open, client: client, inspected: open.inspection))
    }

    func testNonPrimarySlotAndDigestSubstitution() async throws {
        let network = try await MediaPageNetwork([.init()])
        try await withCard(network) { _, review, _ in
            XCTAssertEqual(review.stripPictures.count, 1)
            let first = try XCTUnwrap(review.item["candidates"].array.first)
            let slot = try XCTUnwrap(first["slots"].array.first)
            for (key, value) in [("object_version", WatchValue.integer(9)), ("size", .integer(9)), ("sha256", .string(fixtureDigest)),
                                 ("slot_id", .string("reference"))] {
                let changed = replacing(first, "slots", .array([replacing(slot, key, value)]))
                let item = replacing(review.item, "candidates", .array([changed]))
                let next = try? MediaReview.of(review.entry, round: review.round, item: item, checkListedTarget: false)
                if key == "slot_id" {
                    let other = try XCTUnwrap(next)
                    XCTAssertTrue(other.stripPictures.isEmpty)
                    XCTAssertFalse(review.matches(other))
                } else { XCTAssertNil(next, key) }
            }
        }
    }

    func testHeldReadLosesItsAuthorityAndRetainsDraft() async throws {
        let network = try await MediaPageNetwork([.init(), .init()])
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession()
            defer { session.clear() }
            let card = try await open(session, fixture.client, 0)
            card.type("Stay with the first take.")
            network.slow.add("media_item_get")
            fixture.device.permit(4)
            let before = fixture.requests("/v1/queries/media_item_get").count
            card.press(.decide(card.own("accepted")), displayed: try XCTUnwrap(card.snapshot))
            let deadline = ContinuousClock.now + .seconds(3)
            while fixture.requests("/v1/queries/media_item_get").count == before, ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(5))
            }
            XCTAssertTrue(card.state.isSending)
            session.display(try selection(1), client: fixture.client)
            while card.state.isBusy { try await Task.sleep(for: .milliseconds(5)) }
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(network.decisions.values.isEmpty)
            XCTAssertFalse(card.state.problems.isEmpty)
            let notes = try await MediaPageNetwork.notes(fixture)
            XCTAssertEqual(notes["item-0".opaqueID]?["note"].string, "Stay with the first take.")
        }
    }
}
