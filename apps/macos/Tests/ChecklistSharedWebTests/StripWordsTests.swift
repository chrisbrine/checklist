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
            try await view.wait("the reason") { view.shows("Watching verified originals…") && self.button("keep", view)?.isEnabled == false }
            XCTAssertEqual(surface.bounds.height, height, accuracy: 0.5)
            card.failed = true
            try await view.wait("the failure") { view.shows("Preview unavailable. Inspect the verified original in Closer look.") }
            card.failed = false
            card.seen = seen
            try await view.wait("the ready strip") { self.button("keep", view)?.isEnabled == true && !view.texts.contains { $0.contains("verified originals…") } }
            XCTAssertEqual(surface.bounds.height, height, accuracy: 0.5)
        }
    }
}
