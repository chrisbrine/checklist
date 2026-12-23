import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistPreferences
@testable import ChecklistStyle
@testable import ChecklistTransport

/// CL-824: who owns the note and the picked candidate. A suggestion's belong to it and leave with it. The owner's stay.
final class MediaPageNoteTests: MediaPageCase {
    private let old = MediaPageNetwork.Take(suggestion: ("changes_requested", "OLD: the hands stop at the waist."))
    private let correction = MediaPageNetwork.Advice(item: 0, disposition: "accepted", note: "NEW: the loop is clean, take it.")

    /// The agent corrects its suggestion while the card is open, or the take is replaced and has its own suggestion.
    func testKeepSignsOnlyTheSuggestionThatTheCardShows() async throws {
        for isReplaced in [false, true] {
            let network = try await MediaPageNetwork([old, old])
            try await network.open { views, fixture in
                let view = views[0]
                fixture.device.permit(4)
                try await view.wait("the first suggestion") { view.isEnabled(self.keep(0)) }
                if isReplaced { network.replaced.add(0) }
                network.advice.add(correction)
                try await view.press("Refresh round")
                try await view.wait("the note of the shown suggestion") { self.notes(view).map(\.stringValue) == [self.correction.note, self.old.suggestion?.note] }
                try await view.press(keep(0))
                try await view.wait("the decision") { network.decisions.values.count == 1 }
                let sent = try XCTUnwrap(network.decisions.values.first)
                XCTAssertEqual([sent.method, sent.fields["suggestion"]], ["media_adopt_suggestion", "corrected"])
                let kept = try await MediaPageNetwork.notes(fixture)
                XCTAssertTrue(kept.isEmpty, "The owner typed nothing: \(kept)")
            }
        }
    }

    /// The first note is the suggestion's and the second one the owner's. Both agents correct themselves before the next visit.
    func testAtTheNextVisitTheOwnersTextIsThereAndAnOldSuggestionIsNot() async throws {
        let network = try await MediaPageNetwork([old, old]), mine = "My own words."
        try await network.open { views, fixture in
            fixture.device.permit(4)
            try await views[0].wait("both suggestions") { self.notes(views[0]).map(\.stringValue) == Array(repeating: self.old.suggestion?.note, count: 2) }
            type(mine, into: notes(views[0])[1])
            for item in 0..<2 { network.advice.add(.init(item: item, id: "corrected-\(item)", disposition: "accepted", note: correction.note)) }
            try await views[0].press("Refresh round")
            try await views[0].wait("the corrected suggestions") { self.notes(views[0]).map(\.stringValue) == [self.correction.note, mine] }
            var saved: [OpaqueID: WatchValue] = [:]
            for _ in 0..<100 where saved.isEmpty { saved = try await MediaPageNetwork.notes(fixture); try await Task.sleep(for: .milliseconds(20)) }
            views[0].close()
            try await assertGroupDecision(leavesOut: ["item-1"], notes: saved)
            let view = try await MediaPageNetwork.page(fixture)
            defer { view.close() }
            try await view.wait("the notes of the next visit") { self.notes(view).map(\.stringValue) == [self.correction.note, mine] && view.isEnabled(self.keep(1)) }
            try await view.press(keep(1))
            try await view.wait("the owner's decision") { network.decisions.values.count == 1 }
            XCTAssertEqual(network.decisions.values.first?.method, "media_decide")
            XCTAssertEqual(network.decisions.values.first?.fields["note"], mine)
            try await view.wait("the sent note to leave") { self.notes(view).map(\.stringValue) == [self.correction.note, ""] }
            let kept = try await MediaPageNetwork.notes(fixture)
            XCTAssertTrue(kept.isEmpty, "\(kept)")
        }
    }

    /// Only a note of the owner keeps an item out of a group decision.
    private func assertGroupDecision(leavesOut items: [String], notes: [OpaqueID: WatchValue]) async throws {
        let entries = (0..<2).map { ["item_id": "item-\($0)", "expected_revision": 3, "target_id": "target-\($0)", "review_basis_signature": fixtureDigest,
                                     "title": "Item \($0)", "disposition": "pending", "candidate_ids": ["candidate-\($0)"]] as [String: Any] }
        let client = try OwnerFixture { _, _, _ in false }.client
        let query = MediaBulkSelection(api: .init(client: client, project: "p"), round: "round", list: .null, explicit: nil, filter: .object([:]))
        let preview = try MediaBulkPreview(snapshot: wire(["unpublished": 0, "entries": entries]), query: query,
                                           choice: .init(disposition: .accepted, note: "", undecidedOnly: true), drafts: notes)
        XCTAssertEqual(preview.items.count, 2 - items.count, "\(preview.omissions)")
        XCTAssertEqual(Set(notes.keys), Set(items.map(\.opaqueID)))
    }

    /// Another view of the same item, such as Closer look, saves a note. The card shows it when it reads again.
    func testANoteFromAnotherViewReachesTheCard() async throws {
        let network = try await MediaPageNetwork([old, alone])
        try await network.open(windows: 2) { views, _ in
            for view in views { try await view.wait("the suggestion") { self.notes(view).map(\.stringValue) == [self.old.suggestion?.note, ""] } }
            type("Written over there.", into: notes(views[0])[0])
            try await Task.sleep(for: .milliseconds(200))
            try await views[1].press("Refresh round")
            try await views[1].wait("the note of the other view") { self.notes(views[1])[0].stringValue == "Written over there." }
        }
    }

    /// The agent named the second candidate. The owner keeps it with one press, or picks the other one and decides alone.
    func testAPickThatDiffersIsTheOwnersOwnDecision() async throws {
        let pair = MediaPageNetwork.Take(files: [("take", "take.mp4"), ("take", "earlier.mp4")], isPair: true)
        for pick in [nil, "Candidate 1 · candidate-0"] {
            let network = try await MediaPageNetwork([pair, alone])
            network.advice.add(.init(item: 0, disposition: "accepted", note: "Take the second.", winner: "candidate-0-b"))
            try await network.open { views, fixture in
                let view = views[0]
                fixture.device.permit(4)
                try await view.wait("both candidates") { view.isEnabled(self.keep(0)) && view.shows("Candidate 1") && view.shows("Candidate 2") }
                if let pick { try await view.pick(pick, from: "Candidate 2 · candidate-0-b") }
                try await view.press(keep(0))
                try await view.wait("the decision") { network.decisions.values.count == 1 }
                let sent = try XCTUnwrap(network.decisions.values.first)
                XCTAssertEqual([sent.method, sent.fields["winner"]], pick == nil ? ["media_adopt_suggestion", ""] : ["media_decide", "candidate-0"])
            }
        }
    }
}
