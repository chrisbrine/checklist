import ChecklistTestFixtures
@testable import ChecklistMediaTestFixtures
@testable import ChecklistNeedsYou
import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-824: exercise the media round desk and its local receipt sheet without a second request list.
final class MediaNeedsYouTests: MediaPageCase {
    private struct ReceiptsHost: View {
        let model: OwnerInboxModel
        let client: ChecklistClient
        let openMedia: (String, String, String?) -> Void

        var body: some View {
            InboxMediaReceipts(model: model, client: client, visible: ["p".opaqueID], openMedia: openMedia)
                .task(id: model.refreshID) { try? await model.read(using: client) }
        }
    }

    private let pair = MediaPageNetwork.Take(files: [("take", "take.mp4"), ("take", "earlier.mp4")], isPair: true)
    private let receipt = "Media decision · item-0"
    private let changed = "The target changed. Refresh and inspect the current version."

    private func open(_ takes: [MediaPageNetwork.Take], _ prepare: (MediaPageNetwork) -> Void = { _ in },
                      _ test: (OwnerInboxModel, MediaRoundDesk, MediaCardState, MediaPageNetwork, OwnerFixture) async throws -> Void) async throws {
        let network = try await MediaPageNetwork(takes)
        prepare(network)
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(8)
            let model = OwnerInboxModel(windowID: UUID())
            try await model.read(using: fixture.client)
            let page = try await OwnerInboxPage.read(fixture.client, status: .open)
            let entry = try XCTUnwrap(page.entries.first)
            XCTAssertEqual(page.entries.count, takes.count)
            XCTAssertEqual(model.count, takes.count)
            let desk = MediaRoundDesk.of(fixture.client, .init("p", "round"))
            let state = desk.state(entry)
            desk.open(state, isCard: false)
            try await desk.refresh(state)
            defer { desk.close(state, isCard: false, didSend: model.invalidate) }
            try await test(model, desk, state, network, fixture)
        }
    }

    private func openRow(_ title: String, in view: HostedView) async throws {
        try await view.wait("the row “\(title)”") { view.texts.contains { $0.contains(title) } }
        try await view.press(try XCTUnwrap(view.texts.first { $0.contains(title) }))
    }

    /// Both candidates, with and without a suggestion, each with the words that the agent also used.
    func testTheDeskSignsTheCandidateAndTheWordsThatItShows() async throws {
        try await signs("accepted", winner: "candidate-0")
        try await signs("accepted", winner: "candidate-0-b")
        try await signs("changes_requested", winner: nil)
    }

    private func signs(_ choice: String, winner: String?) async throws {
        let words = "The arms jump.", advice = MediaPageNetwork.Advice(item: 0, disposition: choice, note: words, winner: "candidate-0-b")
        try await open([pair, alone], { $0.advice.add(advice) }) { _, desk, state, network, fixture in
            let review = try XCTUnwrap(state.review)
            XCTAssertEqual(state.note.own, "")
            desk.typeOwn(words, in: state)
            if let winner { desk.chooseOwn(winner, in: state) }
            await desk.flushSaves()
            let saved = try await MediaPageNetwork.notes(fixture)["item-0".opaqueID]
            XCTAssertEqual(saved?["note"].string, words)
            await desk.decide(.init(disposition: choice, note: words, winner: winner), on: review, Set(review.evidence), in: state)
            XCTAssertEqual(network.decisions.values.count, 1)
            XCTAssertEqual(network.decisions.values.first?.method, "media_decide")
            XCTAssertEqual(network.decisions.values.first?.fields, [
                "item": "item-0", "disposition": choice, "note": words, "winner": winner ?? "", "suggestion": "",
            ])
        }
    }

    private func assertSingleTakeRemains(_ model: OwnerInboxModel, fixture: OwnerFixture) async throws {
        try await model.read(using: fixture.client)
        XCTAssertEqual(model.count, 1)
        let remaining = try await OwnerInboxPage.read(fixture.client, status: .open)
        XCTAssertEqual(remaining.entries.map(\.id.id), ["item-1"])
    }

    /// The waiting count and saved receipts follow each step of the owner at once.
    func testTheListsFollowADecisionAndItsReceipt() async throws {
        try await open([alone, alone]) { model, desk, state, _, fixture in
            let review = try XCTUnwrap(state.review)
            await desk.decide(.init(disposition: "accepted", note: "", winner: nil), on: review, Set(review.evidence), in: state)
            XCTAssertTrue(state.decision.isReceipt)
            try await assertSingleTakeRemains(model, fixture: fixture)

            let openedMedia = Record<String>()
            let sheet = HostedView(
                ReceiptsHost(model: model, client: fixture.client) { project, item, round in
                    openedMedia.add("\(project):\(item):\(round ?? "nil")")
                },
                size: CGSize(width: 960, height: 680)
            )
            defer { sheet.close() }
            try await openRow(receipt, in: sheet)
            try await sheet.wait("the receipt of the earlier visit") { sheet.shows("Decision recorded") && sheet.isEnabled("Acknowledge receipt") }
            try await sheet.press("Acknowledge receipt")
            try await sheet.wait("the empty list") { model.mediaHistory.isEmpty && !sheet.texts.contains { $0.contains(self.receipt) } }
            XCTAssertTrue(sheet.shows("Decision recorded"), "The sheet still says what was recorded")
            XCTAssertFalse(sheet.shows("Acknowledge receipt"))
            try await sheet.press("Open in Media review")
            XCTAssertEqual(openedMedia.values, ["p:item-0:round"])
        }
    }

    /// The owner signs and leaves before the reply arrives; the callback still fires when the send ends.
    func testTheListsHearOfADecisionWhoseFormIsGone() async throws {
        try await open([alone, alone], { $0.sending.add(0.4) }) { model, desk, state, network, fixture in
            let review = try XCTUnwrap(state.review)
            let told = Record<Bool>()
            let send = Task { await desk.decide(.init(disposition: "accepted", note: "", winner: nil), on: review, Set(review.evidence), in: state) }
            for _ in 0..<50 where !state.isSending { try await Task.sleep(for: .milliseconds(10)) }
            XCTAssertTrue(state.isSending)
            desk.close(state, isCard: false) { told.add(true); model.invalidate() }
            await send.value
            XCTAssertEqual(told.values.count, 1)
            try await assertSingleTakeRemains(model, fixture: fixture)
            XCTAssertEqual(network.decisions.values.count, 1)
        }
    }

    /// A refusal leaves the lists, the note and the choice as they are and says why, until the owner retries.
    func testARefusedDecisionKeepsTheDraftAndTheLists() async throws {
        try await open([alone, alone], { $0.denied.add(true) }) { model, desk, state, network, fixture in
            let review = try XCTUnwrap(state.review)
            desk.typeOwn("The arms jump.", in: state)
            await desk.decide(.init(disposition: "changes_requested", note: "The arms jump.", winner: nil), on: review, Set(review.evidence), in: state)
            XCTAssertEqual(state.issue, changed)
            XCTAssertEqual(state.note.own, "The arms jump.")
            XCTAssertEqual(model.count, 2)
            state.issue = nil
            try await desk.refresh(state)
            network.denied.add(false)
            let fresh = try XCTUnwrap(state.review)
            await desk.decide(.init(disposition: "changes_requested", note: state.note.own, winner: nil), on: fresh, Set(fresh.evidence), in: state)
            try await model.read(using: fixture.client)
            XCTAssertEqual(network.decisions.values.first?.fields["note"], "The arms jump.")
            XCTAssertEqual(model.count, 1)
        }
    }

    /// Another take stands there meanwhile. The old review signs nothing, and the new take keeps the saved note.
    func testAChangeFromElsewhereNeedsANewLook() async throws {
        try await open([pair, alone]) { model, desk, state, network, _ in
            let review = try XCTUnwrap(state.review)
            desk.typeOwn("Fine.", in: state)
            desk.chooseOwn("candidate-0", in: state)
            network.replaced.add(0)
            await desk.decide(.init(disposition: "accepted", note: "Fine.", winner: "candidate-0"), on: review, Set(review.evidence), in: state)
            XCTAssertEqual(state.issue, changed)
            XCTAssertTrue(network.decisions.values.isEmpty)
            state.issue = nil
            try await desk.refresh(state)
            let fresh = try XCTUnwrap(state.review)
            XCTAssertEqual(state.note.own, "Fine.", "The note stays")
            XCTAssertEqual(MediaDecisionStep.decision(fresh, inspected: Set(fresh.evidence),
                                                      choice: .init(disposition: "accepted", note: "Fine.", winner: nil)),
                           "Choose the approved candidate.")
            XCTAssertEqual(model.count, 2)
        }
    }
}
