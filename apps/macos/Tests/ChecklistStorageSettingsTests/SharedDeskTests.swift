import XCTest
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

@MainActor final class SharedDeskTests: XCTestCase {
    func selection(_ index: Int, revision: Int = 3, waiting: Int = 1) throws -> StripSelection {
        let name = "item-\(index)", target = "target-\(index)"
        var media = DisplayedMedia()
        let header = ["id": "round", "project_id": "p", "state": "open", "revision": "2", "waiting_count": String(waiting)]
        let result = ["unsent": "1", "without_ticket": "0"]
        let query = ProjectionQuery(["v1", "owner", "web", "v1", "projects", "p1_70", "media", "rounds", "round"], projectID: "p")
        try media.record(wire(["item": ["summary": header, "result": result]]), for: query, kind: .header)
        let row = ["id": name, "target_id": target, "round_id": "round", "revision": String(revision)]
        let page = try wire(["project_id": "p", "parent_id": "round", "rows": [row]])
        try media.record(page, for: .init(query.path + ["items"], projectID: "p"), kind: .items)
        return try StripSelection(["round": "round", "item": name, "target": target, "revision": String(revision)], media: media, project: "p")
    }

    func open(_ session: StripSession, _ client: ChecklistClient, _ index: Int, revision: Int = 3, waiting: Int = 1) async throws -> StripCard {
        session.propose(try selection(index, revision: revision, waiting: waiting), client: client)
        let end = ContinuousClock.now + .seconds(4)
        while (session.card?.review == nil || session.card?.state.isReading == true), ContinuousClock.now < end {
            try await Task.sleep(for: .milliseconds(5))
        }
        let card = try XCTUnwrap(session.card)
        let review = try XCTUnwrap(card.review, "\(card.state.problems)")
        card.seen = Set(review.evidence) // Except for the playback tests, start with an already inspected synthetic take.
        return card
    }

    func compare(_ lhs: OwnerAction, _ rhs: OwnerAction) throws {
        XCTAssertEqual(lhs.intent.method, rhs.intent.method)
        let a = try lhs.intent.parts().normalized, b = try rhs.intent.parts().normalized
        XCTAssertEqual(a, b)
        XCTAssertEqual(a.ownerDigest, b.ownerDigest)
    }

    func withCard(_ network: MediaPageNetwork, _ test: (StripCard, MediaReview, ChecklistClient) async throws -> Void) async throws {
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession()
            defer { session.clear() }
            let card = try await open(session, fixture.client, 0)
            try await test(card, XCTUnwrap(card.review), card.client)
        }
    }

    func testCanonicalChoicesAdoptionAndSameTextEdit() async throws {
        let take = MediaPageNetwork.Take(suggestion: ("needs_look", "A note"), files: [("take", "a.png"), ("take", "b.png")], isPair: true)
        let network = try await MediaPageNetwork([take])
        try await withCard(network) { card, review, client in
            let native = MediaRoundDesk.of(client, .init("p", "round"))
            XCTAssertTrue(native === card.desk)
            let suggestion = try XCTUnwrap(review.suggestion)
            let keep = try XCTUnwrap(card.keep)
            try compare(keep.action(review: review, inspected: review.inspection, client: client),
                        card.state.choice(suggestion.disposition).action(review: review, inspected: review.inspection, client: client))
            card.type("Edited")
            card.type("A note")
            XCTAssertNil(card.keep, "Text equality must not authorize adoption")
            for disposition in review.dispositions {
                for candidate in review.candidates {
                    let shared = card.own(disposition, winner: candidate)
                    let own = MediaDecisionConfirmation(disposition: disposition, note: "A note", winner: candidate)
                    try compare(shared.action(review: review, inspected: review.inspection, client: client),
                                own.action(review: review, inspected: review.inspection, client: client))
                }
            }
            XCTAssertThrowsError(try card.own("accepted", winner: "foreign").action(review: review, inspected: review.inspection, client: client))
            card.type("")
            XCTAssertThrowsError(try card.own("changes_requested").action(review: review, inspected: review.inspection, client: client))
        }
    }

    func testSingleFactMutationsAndScope() async throws {
        let review = try MediaDeskWorld().review("a")
        XCTAssertTrue(review.matches(review))
        XCTAssertTrue(try selection(0).project == "p")
        let target = review.target
        let changes: [(String, WatchValue)] = [
            ("revision", .integer(4)), ("owner_dispositions", .array([.string("accepted")])),
            ("candidates", .array(review.item["candidates"].array.reversed())),
            ("agent_suggestions", .array([.object(["id": .string("new")])])),
            ("target", replacing(target, "candidate_ids", .array([.string("c1-a"), .string("c0-a")]))),
            ("target", replacing(target, "review_basis_signature", .string(fixtureDigest))),
            ("target", replacing(target, "id", .string("other"))),
        ]
        for (field, value) in changes {
            let item = replacing(review.item, field, value)
            let next = try MediaReview.of(review.entry, round: review.round, item: item, checkListedTarget: false)
            XCTAssertFalse(review.matches(next), field)
        }
        let manifest = replacing(review.round["manifest"], "digest", .string(String(repeating: "b", count: 64)))
        for (field, value) in [("observed_context_token", WatchValue.string("other")), ("manifest", manifest), ("revision", .integer(4))] {
            let round = replacing(review.round, field, value)
            let next = try MediaReview.of(review.entry, round: round, item: review.item, checkListedTarget: false)
            XCTAssertFalse(review.matches(next), field)
        }
        for field in ["project_id", "round_id", "id"] {
            let item = replacing(review.item, field, .string("neighbor"))
            XCTAssertThrowsError(try MediaReview.of(review.entry, round: review.round, item: item, checkListedTarget: false))
        }
    }

    func replacing(_ original: WatchValue, _ key: String, _ value: WatchValue) -> WatchValue {
        .object(original.fields.merging([key: value]) { $1 })
    }

    func testLaterProposalCrashAndOriginalRetry() async throws {
        let network = try await MediaPageNetwork([.init(), .init()])
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession(), other = StripSession()
            defer { session.clear(); other.clear() }
            let card = try await open(session, fixture.client, 0)
            let second = try await open(other, fixture.client, 0)
            let long = String(repeating: "w", count: 3999) + "A"
            card.type(long)
            XCTAssertEqual(second.note, long)
            let original = try XCTUnwrap(card.snapshot)
            second.type(String(long.dropLast()) + "B")
            card.press(.decide(card.own("accepted")), displayed: original)
            XCTAssertFalse(card.state.isBusy)
            let updated = try XCTUnwrap(card.snapshot)
            session.clear()
            card.press(.decide(card.own("accepted")), displayed: updated)
            XCTAssertFalse(card.state.isBusy)
            let reopened = try await open(session, fixture.client, 0)
            XCTAssertEqual(reopened.note, second.note)
            let choice = reopened.own("accepted")
            network.loss.add(.request)
            fixture.device.permit(8)
            reopened.press(.decide(choice), displayed: try XCTUnwrap(reopened.snapshot))
            XCTAssertTrue(second.state.isSending)
            while reopened.state.isBusy { try await Task.sleep(for: .milliseconds(5)) }
            XCTAssertTrue(second.state.decision.isUnknown, "\(second.state.problems)")
            session.clear()
            network.loss.add(nil)
            let retry = try await open(session, fixture.client, 0)
            XCTAssertTrue(network.decisions.values.isEmpty)
            retry.press(.retry, displayed: try XCTUnwrap(retry.snapshot))
            while retry.state.isBusy { try await Task.sleep(for: .milliseconds(5)) }
            let ids = fixture.requests("/v1/commands/media_decide").compactMap { $0.headers["checklist-command-id"] }
            XCTAssertEqual(ids.count, 2)
            XCTAssertEqual(Set(ids).count, 1)
            XCTAssertEqual(network.decisions.values.count, 1)
            XCTAssertEqual(network.decisions.values.first?.fields["note"], choice.note)
            session.clear()
            let again = try await open(session, fixture.client, 0, revision: 4)
            try await withdrawOnce(again, network)
        }
    }

    func testPassiveSelectionCannotAcknowledgeRecoveredReceipt() async throws {
        let network = try await MediaPageNetwork([.init()])
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession()
            defer { session.clear() }
            let card = try await open(session, fixture.client, 0)
            network.loss.add(.reply)
            fixture.device.permit(4)
            card.press(.decide(card.own("accepted")), displayed: try XCTUnwrap(card.snapshot))
            while card.state.isBusy { try await Task.sleep(for: .milliseconds(5)) }
            XCTAssertTrue(card.state.decision.isUnknown)
            session.clear()
            network.loss.add(nil)
            let restored = try await open(session, fixture.client, 0, revision: 4)
            let receipt = restored.state.decision
            XCTAssertTrue(receipt.isReceipt)
            session.clear()
            let again = try await open(session, fixture.client, 0, revision: 4)
            XCTAssertEqual(again.state.decision, receipt, "A proposal cannot acknowledge a recorded decision")
            again.press(.acknowledge, displayed: try XCTUnwrap(again.snapshot))
            while again.state.isBusy { try await Task.sleep(for: .milliseconds(5)) }
            XCTAssertFalse(again.state.decision.isReceipt)
            XCTAssertEqual(again.state.decision.result, receipt.result)
            XCTAssertEqual(network.decisions.values.count, 1)
        }
    }

    private func withdrawOnce(_ again: StripCard, _ network: MediaPageNetwork) async throws {
        let recorded = try XCTUnwrap(again.snapshot)
        again.press(.withdraw, displayed: recorded)
        again.press(.withdraw, displayed: recorded)
        while again.state.isBusy { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(network.decisions.values.map(\.method), ["media_decide", "media_decision_withdraw"])
        XCTAssertEqual(network.decisions.values.last?.fields["item"], "item-0")
    }

    func testSameServicePressToRecorded() async throws {
        let count = ProcessInfo.processInfo.environment["CL861_TIMING"] == nil ? 2 : 32
        let network = try await MediaPageNetwork(Array(repeating: .init(), count: count))
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(count * 2)
            var elapsed = [[Double](), [Double]()]
            for index in 0..<count {
                let session = StripSession()
                defer { session.clear() }
                let card = try await open(session, fixture.client, index)
                let review = try XCTUnwrap(card.review), snapshot = try XCTUnwrap(card.snapshot)
                let shared = [1, 2].contains(index % 4)
                let choice = card.own("accepted")
                let ms = try await latency(card, review, snapshot, choice, shared)
                elapsed[shared ? 1 : 0].append(ms)
                while card.state.isBusy || card.state.isReading { try await Task.sleep(for: .milliseconds(2)) }
            }
            print("CL861 milliseconds native then shared \(elapsed)")
            XCTAssertEqual(network.decisions.values.count, count)
        }
    }
    private func latency(_ card: StripCard, _ review: MediaReview, _ snapshot: StripSnapshot, _ choice: MediaDecisionConfirmation, _ shared: Bool) async throws -> Double {
        if !shared {
            card.desk.open(card.state, isCard: true)
            card.session?.clear()
            while card.state.isReading { try await Task.sleep(for: .milliseconds(2)) }
        }
        defer { if !shared { card.desk.close(card.state, isCard: true) } }
        let start = ProcessInfo.processInfo.systemUptime
        if shared { card.press(.decide(choice), displayed: snapshot) }
        else { Task { await card.desk.decide(choice, on: review, card.seen, in: card.state) } }
        while card.state.decision.result == nil && ProcessInfo.processInfo.systemUptime - start < 3 {
            try await Task.sleep(for: .microseconds(200))
        }
        let ms = (ProcessInfo.processInfo.systemUptime - start) * 1000
        guard case .committed = card.state.decision.result else {
            XCTFail("Missing receipt for \(review.targetID) · \(card.state.problems)")
            throw WatchIssue.changed
        }
        return ms
    }
}
