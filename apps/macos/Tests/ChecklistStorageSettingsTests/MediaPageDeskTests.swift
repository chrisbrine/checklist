import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistStyle
@testable import ChecklistTransport

/// CL-824: the cards of a round, Closer look and a second window share their notes, reads and decisions.
final class MediaPageDeskTests: MediaPageCase {
    private let advised = MediaPageNetwork.Take(suggestion: ("accepted", "Advice of the agent."))
    private let pair = MediaPageNetwork.Take(files: [("take", "take.mp4"), ("take", "earlier.mp4")], isPair: true)
    private let first = "Candidate 1 · candidate-0", second = "Candidate 2 · candidate-0-b"
    private let old = "Information may be out of date"

    // MARK: Notes

    /// The owner had written on every card. Each visit shows all of it, whatever order the answers have, and Keep never sends the agent's words instead.
    func testEveryVisitShowsAndSavesTheNotesOfAllCards() async throws {
        let network = try await MediaPageNetwork([advised, advised, alone]), size = CGSize(width: 868, height: 2_300)
        try await network.open(size: size) { views, fixture in
            fixture.device.permit(4)
            try await views[0].wait("three boxes") { self.notes(views[0]).count == 3 }
            for item in 0..<2 {
                type("No. The arms jump \(item).", into: notes(views[0])[item])
                try await Task.sleep(for: .milliseconds(300))
            }
            views[0].close()
            for visit in 0..<8 {
                network.jitter.add([0, 0.05, 0.2][visit % 3])
                try await assertNotes(on: MediaPageNetwork.page(fixture, size: size), fixture, visit: visit)
            }
            let view = try await MediaPageNetwork.page(fixture, size: size)
            defer { view.close() }
            for item in 0..<2 { try await view.press(keep(item)) }
            try await view.wait("both decisions") { network.decisions.values.count == 2 }
            XCTAssertEqual(network.decisions.values.map(\.method), ["media_decide", "media_decide"])
            XCTAssertEqual(Set(network.decisions.values.map { $0.fields["note"] }), ["No. The arms jump 0.", "No. The arms jump 1."])
        }
    }

    private func assertNotes(on view: HostedView, _ fixture: OwnerFixture, visit: Int) async throws {
        defer { view.close() }
        try await view.wait("three boxes") { self.notes(view).count == 3 }
        try await view.wait("the notes at visit \(visit)") { self.notes(view).prefix(2).map(\.stringValue) == ["No. The arms jump 0.", "No. The arms jump 1."] }
        type("Visit \(visit).", into: notes(view)[2])
        try await Task.sleep(for: .milliseconds(200))
        let saved = try await MediaPageNetwork.notes(fixture)
        XCTAssertEqual(saved["item-2".opaqueID]?["note"].string, "Visit \(visit).")
        XCTAssertEqual(saved.count, 3)
        XCTAssertFalse(view.shows(old))
    }

    /// Text that the owner adds while the decision is being sent was not signed, so it stays.
    func testTextTypedWhileSendingStays() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.sending.add(0.6)
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(4)
            try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) }
            type("Short.", into: notes(view)[0])
            try await view.press(accept(0))
            try await Task.sleep(for: .milliseconds(150))
            type("Short. And one more thing.", into: notes(view)[0])
            try await view.wait("the decision") { view.shows("Accept ✓, " + MediaPageNetwork.name(0)) }
            XCTAssertEqual(network.decisions.values.first?.fields["note"], "Short.")
            XCTAssertEqual(notes(view)[0].stringValue, "Short. And one more thing.")
            let saved = try await MediaPageNetwork.notes(fixture)
            XCTAssertEqual(saved["item-0".opaqueID]?["note"].string, "Short. And one more thing.")
        }
    }

    // MARK: Reads

    /// The first read of a card fails, as during a deploy. The reason stays, and the next change brings the card back without a press on it.
    func testACardWhoseFirstReadFailedComesBackWithTheNextChange() async throws {
        let network = try await MediaPageNetwork([alone, alone]), reason = "Request refused · STORE_UNAVAILABLE"
        network.refused.add(1)
        try await network.open { views, _ in
            let view = views[0]
            try await view.wait("the reason") { view.shows(reason) && view.isEnabled(self.accept(0)) }
            try await view.press("Refresh round")
            try await Task.sleep(for: .milliseconds(700))
            XCTAssertTrue(view.shows(reason), "\(view.texts)")
            network.refused.add(nil)
            try await view.press("Refresh round")
            try await view.wait("the card") { !view.shows(reason) && view.isEnabled(self.accept(1)) }
        }
    }

    // MARK: Decisions

    /// Until its outcome is known, the item also stays out of a group decision.
    func testAnOpenOutcomeSettlesWithTheNextChange() async throws {
        let network = try await MediaPageNetwork([alone, alone]), round = WatchID("p", "round")
        network.outcome.add("pending")
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(4)
            try await view.press(accept(0))
            try await view.wait("the open outcome") { view.isEnabled("Check receipt") }
            let open = try await group(open: MediaRoundDesk.openItems(fixture.client, round))
            XCTAssertEqual(open.items.map { $0["item_id"].string }, ["item-1"])
            XCTAssertEqual(open.omissions[.openDecision], 1)
            network.outcome.add(nil)
            try await view.press("Refresh round")
            try await view.wait("the decision") { view.isEnabled("Accept ✓, " + MediaPageNetwork.name(0)) && !view.shows("Check receipt") }
            let settled = try await MediaRoundDesk.openItems(fixture.client, round)
            XCTAssertTrue(settled.isEmpty)
        }
    }

    /// Two windows press at the same moment, on the decision and on its receipt. One decision goes out, and both windows go on.
    func testTwoWindowsSendOneDecisionAndSettleItOnce() async throws {
        for isOpen in [true, false, true, false] { try await decideInTwoWindows(withOpenOutcome: isOpen) }
    }

    private func decideInTwoWindows(withOpenOutcome isOpen: Bool) async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.outcome.add(isOpen ? "pending" : nil)
        try await network.open(windows: 2) { views, fixture in
            fixture.device.permit(6)
            try await pressInAll(views, accept(0))
            if isOpen { try await pressInAll(views, "Check receipt", answering: network) }
            for view in views { try await view.wait("the settled decision") { view.isEnabled("Accept ✓, " + MediaPageNetwork.name(0)) } }
            XCTAssertEqual(network.decisions.values.count, 1)
            XCTAssertFalse(views.contains { $0.shows(old) || $0.shows("Acknowledge receipt") })
        }
    }

    /// Waits until every window offers the button, and presses it in all of them without a pause.
    private func pressInAll(_ views: [HostedView], _ title: String, answering network: MediaPageNetwork? = nil) async throws {
        for view in views { try await view.wait(title) { view.isEnabled(title) } }
        network?.outcome.add(nil)
        views.forEach { $0.pressNow(title) }
    }

    // MARK: Closer look

    /// Opens the sheet of the first card, inspects its original there and signs. The owner does not acknowledge anything.
    private func decideInCloserLook(_ view: HostedView, _ choice: String, note: String = "") async throws -> HostedView {
        try await view.press("Closer look…")
        let sheet = try await view.openedSheet()
        try await sheet.press("Inspect original")
        try await sheet.pick(choice, from: "Choose…")
        if !note.isEmpty { type(note, into: try XCTUnwrap(notes(sheet).first)) }
        try await sheet.press("Sign decision for Item 0")
        return sheet
    }

    /// A window that never opens does not take its sheet away, so the test does. The sheet then removes its copy of the original.
    private func closeCloserLook(_ sheet: HostedView) async throws {
        try await sheet.press("Done")
        sheet.close()
    }

    func testTextTypedAfterCloserLookStaysOnTheCard() async throws {
        let network = try await MediaPageNetwork(Array(repeating: alone, count: 8)), mine = "No, the arms jump."
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(8)
            try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) }
            let sheet = try await decideInCloserLook(view, "Approve", note: "Fine.")
            try await sheet.wait("the recorded decision") { sheet.shows("Decision recorded") }
            XCTAssertEqual(network.decisions.values.first?.fields["note"], "Fine.")
            try await closeCloserLook(sheet)
            try await view.wait("the decision on the card") { view.shows("Accept ✓, " + MediaPageNetwork.name(0)) && self.notes(view)[0].stringValue.isEmpty }
            type(mine, into: notes(view)[0])
            let scroll = try page(view)
            for distance in [2_500, 2_000, -4_500] as [CGFloat] { move(scroll, distance); try await Task.sleep(for: .milliseconds(500)) }
            try await view.wait("the typed note") { self.notes(view).first?.stringValue == mine }
            view.close()
            let next = try await MediaPageNetwork.page(fixture)
            defer { next.close() }
            try await next.wait("the typed note at the next visit") { self.notes(next).first?.stringValue == mine }
        }
    }

    /// The reply to a decision in Closer look is lost. The card says so at once, and offers no other choice until the receipt is there.
    func testAnOpenOutcomeOfCloserLookStandsOnTheCard() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.outcome.add("pending")
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(8)
            try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) }
            let sheet = try await decideInCloserLook(view, "Needs Look")
            try await sheet.wait("the open outcome in the sheet") { sheet.shows("Decision pending") }
            try await closeCloserLook(sheet)
            try await view.wait("the open outcome on the card") { view.shows("Decision pending") && view.isEnabled("Check receipt") }
            XCTAssertFalse(view.shows(accept(0)))
            network.outcome.add(nil)
            try await view.press("Check receipt")
            try await view.wait("the decision") { view.isEnabled("Needs look ✓, " + MediaPageNetwork.name(0)) }
            XCTAssertEqual(network.decisions.values.count, 1)
        }
    }

    /// The owner's note is the same text in Closer look, on the card and in another window, also when the owner empties it.
    func testANoteIsTheSameInEveryView() async throws {
        let network = try await MediaPageNetwork([advised, alone])
        try await network.open(windows: 2) { views, _ in
            for view in views { try await view.wait("the suggestion") { self.notes(view).first?.stringValue == "Advice of the agent." } }
            try await views[0].press("Closer look…")
            let sheet = try await views[0].openedSheet()
            try await sheet.wait("the empty box, because the sheet shows no suggestion") { self.notes(sheet).first?.stringValue == "" }
            type("Written over there.", into: try XCTUnwrap(notes(sheet).first))
            for view in views { try await view.wait("the note of the sheet") { self.notes(view)[0].stringValue == "Written over there." } }
            type("", into: notes(views[1])[0])
            for view in [views[0], sheet] { try await view.wait("the emptied box") { self.notes(view)[0].stringValue.isEmpty } }
            try await closeCloserLook(sheet)
        }
    }

    /// The suggestion's note argues for its own candidate, so it leaves with it and comes back with it.
    func testTheAdviceGoesWhileTheOwnerPicksAnotherCandidate() async throws {
        let network = try await MediaPageNetwork([pair, alone]), text = "Take the second."
        network.advice.add(.init(item: 0, disposition: "accepted", note: text, winner: "candidate-0-b"))
        try await network.open { views, _ in
            let view = views[0]
            try await view.wait("the suggestion") { self.notes(view).first?.stringValue == text }
            try await view.pick(first, from: second)
            try await view.wait("no advice for the other candidate") { self.notes(view)[0].stringValue.isEmpty }
            try await view.pick(second, from: first)
            try await view.wait("the advice again") { self.notes(view)[0].stringValue == text }
        }
    }

    /// Beside another candidate the agent's words are the owner's when the owner writes them, and they are signed.
    func testTheOwnersWordsForAnotherCandidateAreSigned() async throws {
        let network = try await MediaPageNetwork([pair, alone]), text = "Good."
        network.advice.add(.init(item: 0, disposition: "accepted", note: text, winner: "candidate-0-b"))
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(4)
            try await view.wait("the watched loops") { view.isEnabled(self.keep(0)) }
            try await view.pick(first, from: second)
            try await view.wait("no advice for the other candidate") { self.notes(view)[0].stringValue.isEmpty }
            type(text, into: notes(view)[0])
            try await Task.sleep(for: .milliseconds(200))
            let saved = try await MediaPageNetwork.notes(fixture)["item-0".opaqueID]
            XCTAssertEqual(saved?["note"].string, text)
            try await view.press("Accept (suggested), " + MediaPageNetwork.name(0))
            try await view.wait("the decision") { network.decisions.values.count == 1 }
            XCTAssertEqual(network.decisions.values.first?.fields, ["item": "item-0", "disposition": "accepted", "note": text, "winner": "candidate-0", "suggestion": ""])
        }
    }

    /// The sheet shows no suggestion. What the owner picks and writes there is the owner's, also when it is what the agent suggests.
    func testCloserLookSignsTheSuggestedCandidateAndTheSameWords() async throws {
        let network = try await MediaPageNetwork([pair, alone]), text = "Take the second."
        network.advice.add(.init(item: 0, disposition: "accepted", note: text, winner: "candidate-0-b"))
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(8)
            try await view.wait("the suggestion") { self.notes(view).first?.stringValue == text }
            try await view.press("Closer look…")
            let sheet = try await view.openedSheet()
            try await sheet.pressEach("Inspect original", until: "Inspected")
            try await sheet.pick("Approve", from: "Choose…")
            try await sheet.pick(second, from: "Choose…")
            type(text, into: try XCTUnwrap(notes(sheet).first))
            try await sheet.press("Sign decision for Item 0")
            try await view.wait("the decision on the card") { view.shows("Accept ✓, " + MediaPageNetwork.name(0)) }
            XCTAssertEqual(network.decisions.values.map(\.method), ["media_decide"])
            XCTAssertEqual(network.decisions.values.first?.fields, ["item": "item-0", "disposition": "accepted", "note": text, "winner": "candidate-0-b", "suggestion": ""])
            try await closeCloserLook(sheet)
        }
    }
}
