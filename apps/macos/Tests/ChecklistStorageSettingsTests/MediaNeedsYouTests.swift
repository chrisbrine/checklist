@testable import ChecklistNeedsYou
import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-824: exercise the trusted form and its local receipt sheet without a second request list.
final class MediaNeedsYouTests: MediaPageCase {
    private struct Decision: View {
        let model: OwnerInboxModel
        let client: ChecklistClient
        let entry: InboxEntry
        @State private var showing = true
        @State private var receipts = false

        var body: some View {
            VStack {
                if receipts {
                    InboxMediaReceipts(model: model, client: client, visible: ["p".opaqueID])
                } else if showing {
                    Button("Back") { showing = false }
                    Button("Receipts") { receipts = true }
                    ScrollView { OwnerMediaView(entry: entry, client: client, didSend: model.invalidate) }
                }
            }
            .task(id: model.refreshID) { try? await model.read(using: client) }
        }
    }

    private let pair = MediaPageNetwork.Take(files: [("take", "take.mp4"), ("take", "earlier.mp4")], isPair: true)
    private let sign = "Sign decision for Item 0", receipt = "Media decision · item-0"
    private let changed = "The target changed. Refresh and inspect the current version."

    /// No live event arrives. Only the callback can cause a read after the owner acts.
    private func open(_ takes: [MediaPageNetwork.Take], _ prepare: (MediaPageNetwork) -> Void = { _ in },
                      _ test: (HostedView, OwnerInboxModel, MediaPageNetwork, OwnerFixture) async throws -> Void) async throws {
        let network = try await MediaPageNetwork(takes)
        prepare(network)
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(8)
            let model = OwnerInboxModel(windowID: UUID())
            let page = try await OwnerInboxPage.read(fixture.client, status: .open)
            let entry = try XCTUnwrap(page.entries.first)
            let view = HostedView(Decision(model: model, client: fixture.client, entry: entry), size: CGSize(width: 1_300, height: 1_500))
            defer { view.close() }
            try await view.wait("the waiting takes") { page.entries.count == takes.count && model.count == takes.count }
            try await view.wait("the form") { view.isEnabled("Inspect original") }
            try await test(view, model, network, fixture)
        }
    }

    private func openRow(_ title: String, in view: HostedView) async throws {
        try await view.wait("the row “\(title)”") { view.texts.contains { $0.contains(title) } }
        try await view.press(try XCTUnwrap(view.texts.first { $0.contains(title) }))
    }

    private func box(_ view: HostedView) throws -> NSTextField { try XCTUnwrap(notes(view).last) }

    /// Both candidates, with and without a suggestion, each with the words that the agent also used.
    func testTheFormSignsTheCandidateAndTheWordsThatItShows() async throws {
        try await signs("accepted", "Approve", pick: "Candidate 1", winner: "candidate-0")
        try await signs("accepted", "Approve", pick: "Candidate 2", winner: "candidate-0-b")
        try await signs("changes_requested", "Changes Requested", pick: nil, winner: "")
    }

    private func signs(_ choice: String, _ title: String, pick: String?, winner: String) async throws {
        let words = "The arms jump.", advice = MediaPageNetwork.Advice(item: 0, disposition: choice, note: words, winner: "candidate-0-b")
        try await open([pair, alone], { $0.advice.add(advice) }) { view, _, network, fixture in
            try await view.pressEach("Inspect original", until: "Inspected")
            XCTAssertEqual(try box(view).stringValue, "")
            try await view.pick(title, from: "Choose…")
            if let pick { try await view.pick(pick, from: "Choose…") }
            type(words, into: try box(view))
            try await Task.sleep(for: .milliseconds(200))
            let saved = try await MediaPageNetwork.notes(fixture)["item-0".opaqueID]
            XCTAssertEqual(saved?["note"].string, words)
            try await view.press(sign)
            try await view.wait("the decision") { network.decisions.values.count == 1 }
            XCTAssertEqual(network.decisions.values.first?.method, "media_decide")
            XCTAssertEqual(network.decisions.values.first?.fields, ["item": "item-0", "disposition": choice, "note": words, "winner": winner, "suggestion": ""])
        }
    }

    /// The waiting count and saved receipts follow each step of the owner at once.
    func testTheListsFollowADecisionAndItsReceipt() async throws {
        try await open([alone, alone]) { view, model, _, fixture in
            try await view.press("Inspect original")
            try await view.pick("Approve", from: "Choose…")
            try await view.press(sign)
            try await view.wait("the receipt") { view.shows("Decision recorded") && view.isEnabled("Acknowledge receipt") }
            try await view.wait("one waiting take") { model.count == 1 }
            let remaining = try await OwnerInboxPage.read(fixture.client, status: .open)
            XCTAssertEqual(remaining.entries.map(\.id.id), ["item-1"])
            try await view.press("Receipts")
            try await openRow(receipt, in: view)
            try await view.wait("the receipt of the earlier visit") { view.shows("Decision recorded") && view.isEnabled("Acknowledge receipt") }
            XCTAssertFalse(view.shows(sign), "A receipt stands alone")
            try await view.press("Acknowledge receipt")
            try await view.wait("the empty list") { model.mediaHistory.isEmpty && !view.texts.contains { $0.contains(self.receipt) } }
            XCTAssertTrue(view.shows("Decision recorded"), "The form still says what was recorded")
            XCTAssertFalse(view.shows("Acknowledge receipt"))
        }
    }

    /// The owner signs and goes back to the list before the reply is there.
    func testTheListsHearOfADecisionWhoseFormIsGone() async throws {
        try await open([alone, alone], { $0.sending.add(0.7) }) { view, model, network, fixture in
            try await view.press("Inspect original")
            try await view.pick("Approve", from: "Choose…")
            try await view.press(sign)
            try await view.wait("the running decision") { !view.isEnabled(sign) }
            try await view.press("Back")
            try await view.wait("no form") { !view.shows(sign) }
            XCTAssertEqual(model.count, 2)
            try await view.wait("one waiting take") { model.count == 1 }
            let remaining = try await OwnerInboxPage.read(fixture.client, status: .open)
            XCTAssertEqual(remaining.entries.map(\.id.id), ["item-1"])
            XCTAssertEqual(network.decisions.values.count, 1)
        }
    }

    /// A refusal leaves the lists, the note and the choice as they are and says why, until the owner reads the review again.
    func testARefusedDecisionKeepsTheFormAndTheLists() async throws {
        try await open([alone, alone], { $0.denied.add(true) }) { view, model, network, _ in
            try await view.press("Inspect original")
            try await view.pick("Changes Requested", from: "Choose…")
            type("The arms jump.", into: try box(view))
            try await view.press(sign)
            try await view.wait("the reason") { view.shows(changed) && view.isEnabled(sign) }
            XCTAssertEqual(try box(view).stringValue, "The arms jump.")
            XCTAssertEqual(model.count, 2)
            try await view.press("Refresh review")
            try await view.wait("the review without the reason") { !view.shows(changed) && view.isEnabled(sign) }
            network.denied.add(false)
            try await view.press(sign)
            try await view.wait("the decision") { network.decisions.values.first?.fields["note"] == "The arms jump." && model.count == 1 }
        }
    }

    /// The owner decides after a failed Refresh. Its reason goes with the next step.
    func testTheReasonOfAFailedRefreshGoesWithTheNextStep() async throws {
        let reason = "Request refused · STORE_UNAVAILABLE"
        try await open([alone, alone]) { view, _, network, _ in
            try await view.press("Inspect original")
            try await view.pick("Approve", from: "Choose…")
            try await view.wait("the form") { view.isEnabled(sign) }
            network.failing.add("media_item_get")
            try await view.press("Refresh review")
            try await view.wait("the reason") { view.shows(reason) && view.isEnabled(sign) }
            network.failing.add(nil)
            try await view.press(sign)
            try await view.wait("the receipt") { view.shows("Decision recorded") }
            XCTAssertFalse(view.shows(reason))
        }
    }

    /// Another take stands there meanwhile. The old view signs nothing, and the new take needs a new look, choice and pick.
    func testAChangeFromElsewhereNeedsANewLook() async throws {
        try await open([pair, alone]) { view, model, network, _ in
            try await view.pressEach("Inspect original", until: "Inspected")
            try await view.pick("Approve", from: "Choose…")
            try await view.pick("Candidate 1", from: "Choose…")
            type("Fine.", into: try box(view))
            network.replaced.add(0)
            try await view.press(sign)
            try await view.wait("the reason") { view.shows(changed) }
            XCTAssertTrue(network.decisions.values.isEmpty)
            try await view.press("Refresh review")
            try await view.wait("the new take") { !view.shows(changed) && view.isEnabled("Inspect original") && !view.isEnabled(sign) }
            XCTAssertEqual(try box(view).stringValue, "Fine.", "The note stays")
            try await view.pressEach("Inspect original", until: "Inspected")
            try await view.pick("Approve", from: "Choose…")
            try await view.wait("no pick") { view.shows("Choose the approved candidate.") }
            XCTAssertEqual(model.count, 2)
        }
    }
}
