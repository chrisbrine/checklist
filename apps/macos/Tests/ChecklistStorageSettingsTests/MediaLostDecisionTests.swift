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
    private let path = "/v1/commands/media_decide", sign = "Sign decision for Item 0"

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

    /// The owner decides again on the card. The note is still there, and only the second decision counts.
    func testTheCardTakesADecisionAgain() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(.request)
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(6)
            try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) }
            type("Fine.", into: notes(view)[0])
            try await view.press(accept(0))
            try await view.wait("the open decision") { view.shows("Decision pending") && view.shows(waiting) && view.isEnabled("Check receipt") }
            network.loss.add(nil)
            network.contexts.add("context-2")
            try await view.press("Check receipt")
            try await view.wait("the way out") { view.shows(gone) && view.isEnabled(self.accept(0)) }
            XCTAssertFalse(view.shows("Decision pending"))
            XCTAssertEqual(notes(view)[0].stringValue, "Fine.")
            XCTAssertTrue(network.decisions.values.isEmpty)
            try await view.wait("the changed round") { self.context(fixture) == "context-2" && view.isEnabled(self.accept(0)) }
            try await view.press(accept(0))
            try await view.wait("the decision") { view.shows("Accept ✓, " + MediaPageNetwork.name(0)) && !view.shows(gone) }
            XCTAssertEqual(network.decisions.values.map { $0.fields["note"] }, ["Fine."])
            XCTAssertEqual(Set(fixture.requests(path).compactMap { $0.headers["checklist-command-id"] }).count, 2)
        }
    }

    /// The same in Closer look, and in the form that Needs You opens.
    func testCloserLookAndTheFormTakeADecisionAgain() async throws {
        for isSheet in [true, false] {
            let network = try await MediaPageNetwork([alone, alone])
            network.loss.add(.request)
            try await network.open(windows: isSheet ? 1 : 0) { views, fixture in
                fixture.device.permit(6)
                let form = try await isSheet ? sheet(of: views[0]) : self.form(fixture)
                defer { form.close() }
                try await decide(in: form)
                try await form.wait("the open decision") { form.shows("Decision pending") && form.shows(waiting) }
                network.loss.add(nil)
                network.contexts.add("context-2")
                if !isSheet { network.replaced.add(0) }
                try await form.press("Check receipt")
                try await form.wait("the way out") { form.shows(gone) && !form.shows("Decision pending") }
                if !isSheet { try await form.press("Refresh review") }
                try await form.wait("the changed round") { self.context(fixture) == "context-2" }
                try await decide(in: form)
                try await form.wait("the decision") { form.shows("Decision recorded") }
                XCTAssertEqual(network.decisions.values.map { $0.fields["disposition"] }, ["accepted"])
                XCTAssertEqual(fixture.requests(path).count, 2)
            }
        }
    }

    /// The context of the review that every view shows now.
    private func context(_ fixture: OwnerFixture) -> String? {
        (try? MediaDeskWorld.entry("item-0")).flatMap { MediaRoundDesk.of(fixture.client, .init("p", "round")).state($0).review?.contextToken }
    }

    private func sheet(of view: HostedView) async throws -> HostedView {
        try await view.press("Closer look…")
        return try await view.openedSheet()
    }

    private func form(_ fixture: OwnerFixture) throws -> HostedView {
        HostedView(OwnerMediaView(entry: try MediaDeskWorld.entry("item-0"), client: fixture.client, didSend: {}))
    }

    private func decide(in form: HostedView) async throws {
        try await form.press("Inspect original")
        try await form.pick("Approve", from: "Choose…")
        try await form.press(sign)
    }

    /// The server cannot be reached. The decision stays and says so. When the server is back and nothing changed, the owner sends the same one again.
    func testAServerThatStaysAwayKeepsTheDecision() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(6)
            let form = try form(fixture)
            defer { form.close() }
            try await form.wait("the form") { form.isEnabled("Inspect original") }
            network.failing.add("media_decide")
            try await decide(in: form)
            try await form.wait("the open decision") { form.shows("Decision pending") && form.shows(waiting) }
            network.failing.add("/v1/")
            for button in ["Check receipt", "Refresh review", "Check receipt"] {
                try await form.press(button)
                try await form.wait("the reason") { form.shows("Request refused · STORE_UNAVAILABLE") && form.isEnabled("Check receipt") }
                XCTAssertTrue(form.shows("Decision pending") && form.shows(waiting) && !form.shows(gone))
            }
            network.failing.add(nil)
            try await form.press("Check receipt")
            try await Task.sleep(for: .milliseconds(500))
            XCTAssertTrue(form.shows("Decision pending") && !form.shows(gone), "The server is back, but nothing changed")
            try await form.press("Retry original decision")
            try await form.wait("the decision") { form.shows("Decision recorded") }
            XCTAssertEqual(network.decisions.values.count, 1)
            XCTAssertEqual(Set(fixture.requests(path).compactMap { $0.headers["checklist-command-id"] }).count, 1)
        }
    }

    /// Only the reply is lost. The card finds the decision after the next change and does not call it missing.
    func testTheCardFindsARecordedDecision() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(.reply)
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(4)
            try await view.press(accept(0))
            try await view.wait("the open decision") { view.shows("Decision pending") }
            network.contexts.add("context-2")
            try await view.press("Refresh round")
            try await view.wait("the decision") { view.shows("Accept ✓, " + MediaPageNetwork.name(0)) && !view.shows("Decision pending") }
            XCTAssertFalse(view.shows(gone))
            XCTAssertEqual(fixture.requests(path).count, 1)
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

    /// Card, Closer look and Needs You form all end cleanly with a true sentence for deleted rounds and expired receipts.
    func testDeletedRoundAndExpiredReceiptEndInCardCloserLookAndForm() async throws {
        for surface in ["card", "sheet", "form"] {
            try await assertEnded(surface: surface, loss: .request, delete: true, expire: false, expected: deleted)
            try await assertEnded(surface: surface, loss: .reply, delete: false, expire: true, expected: expired)
            try await assertEnded(surface: surface, loss: .reply, delete: true, expire: true, expected: expired)
        }
    }

    private func assertEnded(surface: String, loss: MediaPageNetwork.Loss, delete: Bool, expire: Bool, expected: String) async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(loss)
        try await network.open(windows: surface == "form" ? 0 : 1) { views, fixture in
            fixture.device.permit(6)
            let view = try await openSurface(surface, views: views, fixture: fixture)
            defer { if surface != "card" { view.close() } }
            try await submitPending(surface, in: view)
            network.loss.add(nil); network.isDeleted.add(delete); network.isExpired.add(expire)
            try await view.press("Check receipt")
            try await verifyEnded(view, host: views.first, surface: surface, outcome: (delete, expire, expected), fixture: fixture)
        }
    }

    private func openSurface(_ surface: String, views: [HostedView], fixture: OwnerFixture) async throws -> HostedView {
        surface == "card" ? views[0] : surface == "sheet" ? try await sheet(of: views[0]) : try form(fixture)
    }

    private func submitPending(_ surface: String, in view: HostedView) async throws {
        if surface == "card" { try await view.wait("loop") { view.isEnabled(self.accept(0)) }; try await view.press(accept(0)) }
        else { try await decide(in: view) }
        try await view.wait("pending") { view.shows("Decision pending") && view.shows(waiting) }
    }

    private func verifyEnded(
        _ view: HostedView, host: HostedView?, surface: String, outcome: (delete: Bool, expire: Bool, expected: String), fixture: OwnerFixture
    ) async throws {
        try await view.wait("ended \(surface)") { view.shows(outcome.expected) && !view.shows("Decision pending") }
        try await verifySurfaceState(view, host: host, surface: surface, outcome: outcome)
        let left = try await fixture.client.pendingCommandIDs(), rows = try await MediaDecisionHistory.entries(using: fixture.client)
        XCTAssertTrue(left.isEmpty && rows.isEmpty && fixture.requests(path).count == 1)
    }

    private func verifySurfaceState(
        _ view: HostedView, host: HostedView?, surface: String, outcome: (delete: Bool, expire: Bool, expected: String)
    ) async throws {
        XCTAssertFalse(view.shows(waiting) || view.shows("Request refused · NOT_FOUND"))
        if outcome.delete {
            if let host {
                try await host.wait("round unavailable \(surface)") { host.shows("Round unavailable") && host.shows(outcome.expected) }
                XCTAssertFalse(host.shows("Request refused · NOT_FOUND") || host.shows(waiting))
            }
            try await view.wait("cleared \(surface)") { !view.shows(sign) && !view.shows(accept(0)) && view.shows(outcome.expected) }
        } else if outcome.expire {
            let marker = surface == "card" ? "Accept ✓, " + MediaPageNetwork.name(0) : "Previous decision"
            try await view.wait("open review kept") { view.shows(marker) && view.shows(outcome.expected) }
        }
    }

    /// Pressing Retry original decision on a changed round checks the receipt by itself, and stays fail-closed on foreign 404.
    func testRetryOnChangedRoundChecksReceiptByItself() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(.request)
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(8)
            try await view.wait("loop") { view.isEnabled(self.accept(0)) }
            type("Fine.", into: notes(view)[0])
            try await view.press(accept(0))
            try await view.wait("pending") { view.shows("Decision pending") && view.isEnabled("Retry original decision") }
            network.loss.add(nil); network.contexts.add("context-2"); network.foreign.add(true)
            try await view.press("Retry original decision")
            try await view.wait("fail-closed") {
                view.shows("The target changed. Refresh and inspect the current version.") &&
                    view.shows("Decision pending") && view.isEnabled("Retry original decision")
            }
            network.foreign.add(false)
            try await view.press("Retry original decision")
            try await view.wait("auto-freed") {
                view.shows(gone) && !view.shows("Decision pending") && self.context(fixture) == "context-2" && view.isEnabled(self.accept(0))
            }
            XCTAssertEqual(notes(view)[0].stringValue, "Fine.")
            XCTAssertEqual(fixture.requests(path).count, 1)
        }
    }

    /// Retrying when the receipt has already expired (410) ends with the expired sentence without sending a second POST.
    func testRetryOnExpiredReceiptEndsWithoutResending() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(.reply)
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(6)
            let view = try form(fixture)
            defer { view.close() }
            try await decide(in: view)
            try await view.wait("pending") { view.shows("Decision pending") && view.isEnabled("Retry original decision") }
            network.loss.add(nil); network.isExpired.add(true)
            try await view.press("Retry original decision")
            try await view.wait("expired open review") {
                view.shows(expired) && !view.shows("Decision pending") && view.shows("Previous decision")
            }
            XCTAssertFalse(view.shows(waiting))
            let left = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(left.isEmpty && fixture.requests(path).count == 1)
        }
    }
}
