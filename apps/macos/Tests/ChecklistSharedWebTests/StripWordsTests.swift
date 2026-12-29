@testable import ChecklistMediaTestFixtures
import XCTest
@testable import ChecklistOwner
@testable import ChecklistSharedWeb

/// CL-897: the strip says each thing once. What a press names stays one step away, whole.
extension StripFieldTests {
    func testAReadyStripIsQuietAndKeepsItsProofWithinReach() async throws {
        try await withStrip(praise) { view, card, _, _ in
            let review = try XCTUnwrap(card.review), title = try XCTUnwrap(button("title", view))
            let proof = "Target target-0\nBasis \(review.basis)\nSuggestion suggestion-0"
            let lines = proof.components(separatedBy: "\n")
            XCTAssertEqual(card.snapshot?.identity, proof)
            XCTAssertEqual([title.toolTip, title.accessibilityHelp()], [proof, proof])
            XCTAssertEqual(title.accessibilityLabel(), title.title)
            XCTAssertTrue(view.shows("Suggested by an agent"))
            for words in ["inspected", "Watch", "Keep it or change it", "Accept suggested"] {
                XCTAssertFalse(view.texts.contains { $0.contains(words) }, "\(words) in \(view.texts)")
            }
            XCTAssertFalse(view.texts.contains { $0.contains(review.basis) || $0.contains(String(review.basis.prefix(10))) })
            card.verifying = true
            try await view.wait("the whole target and basis") { lines.allSatisfy(view.shows) }
            card.verifying = false
            try await view.wait("the quiet strip") { !lines.contains(where: view.shows) }
        }
    }

    func testAStripThatWaitsSaysWhyAndNothingMovesWhenItIsReady() async throws {
        try await withStrip(praise) { view, card, _, _ in
            let seen = card.seen, surface = try XCTUnwrap(card.gate.surface), height = surface.bounds.height
            XCTAssertEqual(view.views(WitnessView.self).map(\.bounds.size), Array(repeating: CGSize(width: 36, height: 36), count: 2))
            card.seen = []
            try await view.wait("the reason") {
                view.shows("Look at each picture for a second.") && self.button("keep", view)?.isEnabled == false
            }
            XCTAssertFalse(view.texts.contains { $0.contains("Watching verified originals") })
            XCTAssertEqual(surface.bounds.height, height, accuracy: 0.5)
            card.failed = true
            try await view.wait("the failure") {
                view.shows("Preview unavailable. Inspect in Closer look.") && view.isEnabled("Retry")
            }
            XCTAssertFalse(view.texts.contains { $0.contains("Preview unavailable. Retry") })
            XCTAssertEqual(surface.bounds.height, height, accuracy: 0.5)
            card.failed = false
            card.seen = seen
            try await view.wait("the ready strip") {
                self.button("keep", view)?.isEnabled == true && !view.texts.contains { $0.contains("Look at each picture") }
            }
            XCTAssertEqual(surface.bounds.height, height, accuracy: 0.5)
        }
    }

    func testLoopingTakeShowsActionCopyAndCompactStripHeight() async throws {
        let take = MediaPageNetwork.Take(suggestion: ("accepted", praise))
        let network = try await MediaPageNetwork([take], sheet: (64, 64))
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession(), view = HostedView(DecisionStrip(session: session))
            defer { view.close(); session.clear() }
            session.display(try MediaPageNetwork.selection(0), client: fixture.client)
            try await view.wait("waiting looping take") {
                view.shows("Watch one full loop.") && self.button("keep", view)?.isEnabled == false
            }
            let surface = try XCTUnwrap(session.card?.gate.surface)
            XCTAssertLessThanOrEqual(surface.bounds.height, 115, "Single-take strip should stay compact")
            XCTAssertFalse(view.texts.contains { $0.contains("Watching verified originals") })
        }
    }

    func testPreviewFailureExposesRetryAndRecoversCleanly() async throws {
        let take = MediaPageNetwork.Take(suggestion: ("accepted", praise))
        let network = try await MediaPageNetwork([take], sheet: (64, 64))
        network.failing.add("media_original_read")
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession(), view = HostedView(DecisionStrip(session: session))
            defer { view.close(); session.clear() }
            session.display(try MediaPageNetwork.selection(0), client: fixture.client)
            try await view.wait("preview failure with Retry") {
                session.card?.failed == true && view.shows("Preview unavailable. Inspect in Closer look.") &&
                    view.isEnabled("Retry") && self.button("keep", view)?.isEnabled == false
            }
            XCTAssertTrue(view.views(WitnessView.self).allSatisfy { $0.drawn == nil })
            network.failing.add(nil)
            try await view.press("Retry")
            try await view.wait("recovered verified preview") {
                session.card?.failed == false && !view.isEnabled("Retry") && view.shows("Watch one full loop.") &&
                    !view.views(WitnessView.self).isEmpty && view.views(WitnessView.self).allSatisfy { $0.drawn != nil }
            }
            XCTAssertGreaterThanOrEqual(network.downloads, 1)
        }
    }
}
