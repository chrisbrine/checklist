import ChecklistTestFixtures
@testable import ChecklistMediaTestFixtures
@testable import ChecklistNeedsYou
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-833: what becomes of a decision without a reply. It waits until the server has proved that it never arrived.
/// A decision that the server recorded is never sent again and never cleared as missing.
final class MediaLostDecisionTests: MediaPageCase {
    private let gone = "Your last decision never reached the server, and the round has changed since. Look again before you decide."
    private let deleted = "The round was deleted. The server does not have your last decision."
    private let expired = "The server received your last decision, but its receipt has expired."
    private let waiting = "It is not certain yet whether the server has this decision. Until it is, no other one can be sent."
    private let path = "/v1/commands/media_decide"

    // MARK: The proof

    /// Sends one decision that goes wrong, and hands over what this Mac then knows.
    private func send(_ loss: MediaPageNetwork.Loss, keeps: Bool = false, _ test: (MediaClientPort, MediaPageNetwork) async throws -> Void) async throws {
        let network = try await MediaPageNetwork([.init(suggestion: ("needs_look", "Look.")), alone])
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(4)
            network.loss.add(loss)
            let port = MediaClientPort(fixture.client, .init("p", "round")), entry = try MediaDeskWorld.entry("item-0")
            let review = try await MediaReview.read(fixture.client, entry: entry)
            let choice = MediaDecisionConfirmation(disposition: "needs_look", note: "Look.", winner: nil, suggestion: keeps ? review.suggestion?.id : nil)
            let result = try await port.send(choice, review, inspected: review.inspection, retry: nil)
            XCTAssertTrue(result.isPending)
            try await test(port, network)
            XCTAssertEqual(["/v1/commands/media_decide", "/v1/commands/media_adopt_suggestion"].map { fixture.requests($0).count }, keeps ? [0, 1] : [1, 0], "Nothing is sent twice")
        }
    }

    /// What the app makes of the decision now: "pending", "recorded", "gone", "deleted", "expired", or "unknown".
    private func outcome(_ port: MediaClientPort) async throws -> String {
        let entry = try MediaDeskWorld.entry("item-0"), found = try await port.sent(entry), sent = try XCTUnwrap(found)
        do { return try await port.receipt(sent, entry).isPending ? "pending" : "recorded" } catch {
            let left = try await port.sent(entry)
            XCTAssertEqual(left == nil, error is MediaDecisionIssue, "Only the proof takes it from this Mac: \(error)")
            switch error as? MediaDecisionIssue {
            case .neverArrived: return "gone"
            case .roundDeleted: return "deleted"
            case .receiptExpired: return "expired"
            case nil: return "unknown"
            }
        }
    }

    /// Each thing that a decision is signed for frees it, also a kept suggestion, and nothing else does.
    func testOnlyAChangeOfWhatWasSignedFreesALostDecision() async throws {
        let changes: [(MediaPageNetwork) -> Void] = [{ $0.contexts.add("context-2") }, { $0.dismissed.add(1) }, { $0.replaced.add(0) }]
        for (place, change) in changes.enumerated() {
            try await send(.request, keeps: place == 0) { port, network in
                for _ in 0..<2 { let now = try await outcome(port); XCTAssertEqual(now, "pending") }
                network.replaced.add(1)
                let other = try await outcome(port)
                XCTAssertEqual(other, "pending", "Another item changed")
                change(network)
                let now = try await outcome(port)
                XCTAssertEqual(now, "gone")
            }
        }
    }

    /// Without the server's own words the decision stays, whatever else is known.
    func testNoAnswerAndAForeignAnswerProveNothing() async throws {
        try await send(.request) { port, network in
            network.contexts.add("context-2")
            for path in ["/v1/commands/", "media_round_header", "/v1/"] {
                network.failing.add(path)
                let now = try await outcome(port)
                XCTAssertTrue(["pending", "unknown"].contains(now), "\(path): \(now)")
            }
            network.failing.add(nil)
            network.foreign.add(true)
            let foreign = try await outcome(port)
            XCTAssertEqual(foreign, "unknown")
            network.foreign.add(false)
            let own = try await outcome(port)
            XCTAssertEqual(own, "gone")
        }
    }

    /// The server recorded it, and that itself changed the item. Once it even arrived just after the app had asked for it.
    func testARecordedDecisionIsFoundAlthoughTheItemChanged() async throws {
        for loss in [MediaPageNetwork.Loss.reply, .late] {
            try await send(loss) { port, network in
                network.contexts.add("context-2")
                let now = try await outcome(port)
                XCTAssertEqual(now, "recorded")
                XCTAssertEqual(network.decisions.values.count, 1)
            }
        }
    }

    // MARK: What the owner sees

    /// Recovery via the receipt sheet and desk, including a replaced target.
    func testReceiptSheetAndDeskTakeADecisionAgain() async throws {
        for replace in [false, true] {
            let network = try await MediaPageNetwork([alone, alone])
            network.loss.add(.request)
            try await network.open(windows: 0) { _, fixture in
                fixture.device.permit(6)
                let (entry, desk, state) = try await self.submitPending(fixture)
                let sheet = HostedView(MediaReceiptDetail(entry: entry, client: fixture.client, didSend: {}))
                defer { sheet.close(); desk.close(state, isCard: false) }
                try await sheet.wait("the open decision") { sheet.shows("Decision pending") && sheet.shows(waiting) }
                network.loss.add(nil)
                network.contexts.add("context-2")
                if replace { network.replaced.add(0) }
                try await sheet.press("Check receipt")
                try await sheet.wait("the way out") { sheet.shows(gone) && !sheet.shows("Decision pending") }
                if !replace { try await assertRecheckShowsNoPendingReceipt(sheet) }
                try await desk.refresh(state)
                XCTAssertEqual(state.review?.contextToken, "context-2")
                let review = try XCTUnwrap(state.review)
                await desk.decide(.init(disposition: "accepted", note: "", winner: nil), on: review, Set(review.evidence), in: state)
                try await sheet.wait("the decision") { sheet.shows("Decision recorded") }
                XCTAssertEqual(network.decisions.values.map { $0.fields["disposition"] }, ["accepted"])
                XCTAssertEqual(fixture.requests(path).count, 2)
            }
        }
    }

    private func assertRecheckShowsNoPendingReceipt(_ sheet: HostedView) async throws {
        try await sheet.press("Check receipt")
        try await sheet.wait("fallback text after cleared issue") {
            sheet.shows("No pending receipt remains for this item.")
        }
    }

    private func submitPending(_ fixture: OwnerFixture, note: String = "") async throws -> (InboxEntry, MediaRoundDesk, MediaCardState) {
        let entry = try MediaDeskWorld.entry("item-0")
        let desk = MediaRoundDesk.of(fixture.client, .init("p", "round"))
        let state = desk.state(entry)
        desk.open(state, isCard: false)
        try await desk.refresh(state)
        let review = try XCTUnwrap(state.review)
        if !note.isEmpty { desk.typeOwn(note, in: state) }
        await desk.decide(.init(disposition: "accepted", note: note, winner: nil), on: review, Set(review.evidence), in: state)
        return (entry, desk, state)
    }

    /// The server cannot be reached. The decision stays and says so. When the server is back and nothing changed, the owner sends the same one again.
    func testAServerThatStaysAwayKeepsTheDecision() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(6)
            network.failing.add("media_decide")
            let (entry, desk, state) = try await self.submitPending(fixture)
            let sheet = HostedView(MediaReceiptDetail(entry: entry, client: fixture.client, didSend: {}))
            defer { sheet.close(); desk.close(state, isCard: false) }
            try await sheet.wait("the open decision") { sheet.shows("Decision pending") && sheet.shows(waiting) }
            network.failing.add("/v1/")
            for _ in 0..<2 {
                try await sheet.press("Check receipt")
                try await sheet.wait("the reason") { sheet.shows("Request refused · STORE_UNAVAILABLE") && sheet.isEnabled("Check receipt") }
                XCTAssertTrue(sheet.shows("Decision pending") && sheet.shows(waiting) && !sheet.shows(gone))
            }
            network.failing.add(nil)
            try await sheet.press("Check receipt")
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertTrue(sheet.shows("Decision pending") && !sheet.shows(gone), "The server is back, but nothing changed")
            let review = try XCTUnwrap(state.review)
            await desk.retry(on: review, Set(review.evidence), in: state)
            try await sheet.wait("the decision") { sheet.shows("Decision recorded") }
            XCTAssertEqual(network.decisions.values.count, 1)
            XCTAssertEqual(Set(fixture.requests(path).compactMap { $0.headers["checklist-command-id"] }).count, 1)
        }
    }
}

extension MediaLostDecisionTests {
    // MARK: CL-856 deleted round, expired receipt and retry on a changed round

    /// Deleted round and 410 expired receipt end only on Checklist's own proof, including a late arrival before deletion.
    func testDeletedRoundAndExpiredReceiptProofs() async throws {
        for keeps in [false, true] {
            try await send(.request, keeps: keeps) { port, network in
                network.isDeleted.add(true); network.foreignHeader.add(true)
                let foreignRound = try await outcome(port)
                XCTAssertEqual(foreignRound, "unknown", "Foreign 404 on round header proves nothing")
                network.foreignHeader.add(false); network.foreign.add(true)
                let foreignCmd = try await outcome(port)
                XCTAssertEqual(foreignCmd, "unknown", "Foreign 404 on command proves nothing")
                network.foreign.add(false)
                let own = try await outcome(port)
                XCTAssertEqual(own, "deleted")
            }
            try await send(.reply, keeps: keeps) { port, network in
                network.isExpired.add(true); network.foreign.add(true)
                let foreign410 = try await outcome(port)
                XCTAssertEqual(foreign410, "unknown", "Foreign 410 proves nothing")
                network.foreign.add(false)
                let own = try await outcome(port)
                XCTAssertEqual(own, "expired")
            }
        }
        try await send(.late) { port, network in
            network.isDeleted.add(true); network.isExpired.add(true)
            let race = try await outcome(port)
            XCTAssertEqual(race, "expired", "Recorded before deletion must report expired receipt, never absent")
        }
    }

    func testDeletedRoundAndExpiredReceiptEndInReceiptSheet() async throws {
        try await assertEnded(loss: .request, delete: true, expire: false, expected: deleted)
        try await assertEnded(loss: .reply, delete: false, expire: true, expected: expired)
        try await assertEnded(loss: .reply, delete: true, expire: true, expected: expired)
    }

    private func assertEnded(loss: MediaPageNetwork.Loss, delete: Bool, expire: Bool, expected: String) async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(loss)
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(6)
            let (entry, desk, state) = try await self.submitPending(fixture)
            let view = HostedView(MediaReceiptDetail(entry: entry, client: fixture.client, didSend: {}))
            defer { view.close(); desk.close(state, isCard: false) }
            try await view.wait("pending") { view.shows("Decision pending") && view.shows(waiting) }
            network.loss.add(nil); network.isDeleted.add(delete); network.isExpired.add(expire)
            try await view.press("Check receipt")
            try await view.wait("ended") { view.shows(expected) && !view.shows("Decision pending") }
            XCTAssertFalse(view.shows(waiting) || view.shows("Request refused · NOT_FOUND"))
            if delete { try await view.wait("cleared") { state.review == nil && view.shows(expected) } }
            let left = try await fixture.client.pendingCommandIDs(), rows = try await MediaDecisionHistory.entries(using: fixture.client)
            XCTAssertTrue(left.isEmpty && rows.isEmpty && fixture.requests(path).count == 1)
        }
    }

    /// Retrying on a changed round checks the receipt by itself, and stays fail-closed on foreign 404.
    func testRetryOnChangedRoundChecksReceiptByItself() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(.request)
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(8)
            let (entry, desk, state) = try await self.submitPending(fixture, note: "Fine.")
            let review = try XCTUnwrap(state.review)
            let view = HostedView(MediaReceiptDetail(entry: entry, client: fixture.client, didSend: {}))
            defer { view.close(); desk.close(state, isCard: false) }
            try await view.wait("pending") { view.shows("Decision pending") }
            network.loss.add(nil); network.contexts.add("context-2"); network.foreign.add(true)
            await desk.retry(on: review, Set(review.evidence), in: state)
            try await view.wait("fail-closed") {
                view.shows("The target changed. Refresh and inspect the current version.") && view.shows("Decision pending")
            }
            network.foreign.add(false)
            await desk.retry(on: review, Set(review.evidence), in: state)
            try await view.wait("auto-freed") {
                view.shows(gone) && !view.shows("Decision pending") && state.review?.contextToken == "context-2"
            }
            XCTAssertEqual(state.note.own, "Fine.")
            XCTAssertEqual(fixture.requests(path).count, 1)
        }
    }

    /// Retrying when the receipt has already expired (410) ends with the expired sentence without sending a second POST.
    func testRetryOnExpiredReceiptEndsWithoutResending() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(.reply)
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(6)
            let (entry, desk, state) = try await self.submitPending(fixture)
            let review = try XCTUnwrap(state.review)
            let view = HostedView(MediaReceiptDetail(entry: entry, client: fixture.client, didSend: {}))
            defer { view.close(); desk.close(state, isCard: false) }
            try await view.wait("pending") { view.shows("Decision pending") }
            network.loss.add(nil); network.isExpired.add(true)
            await desk.retry(on: review, Set(review.evidence), in: state)
            try await view.wait("expired") { view.shows(expired) && !view.shows("Decision pending") }
            XCTAssertFalse(view.shows(waiting))
            let left = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(left.isEmpty && fixture.requests(path).count == 1)
        }
    }
}
