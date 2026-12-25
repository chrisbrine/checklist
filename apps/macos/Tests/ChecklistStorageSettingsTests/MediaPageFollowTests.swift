import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistStyle
@testable import ChecklistTransport

/// CL-824: every card in view follows the round, plays after a jump, comes back with its window and names a fault.
final class MediaPageFollowTests: MediaPageCase {
    private let tall = CGSize(width: 868, height: 2_300)

    func testEveryCardInViewFollowsEveryChange() async throws {
        let network = try await MediaPageNetwork([alone, alone, alone])
        try await network.open(size: tall) { views, fixture in
            let view = views[0]
            fixture.device.permit(12)
            for change in 0..<3 { try await assertAllFollow("context-\(change)", network, view) }
            for item in 0..<3 { network.advice.add(.init(item: item, id: "new-\(item)", disposition: "accepted", note: "Note \(item).")) }
            try await view.press("Refresh round")
            for item in 0..<3 {
                try await view.press(keep(item))
                try await view.wait("decision \(item)") { network.decisions.values.last?.fields["suggestion"] == "new-\(item)" }
            }
        }
    }

    private func assertAllFollow(_ context: String, _ network: MediaPageNetwork, _ view: HostedView) async throws {
        try await view.wait("three loops before \(context)") { self.ready(view) == [0, 1, 2] }
        network.contexts.add(context)
        try await view.press("Refresh round")
        try await view.wait("three lost inspections after \(context)") { self.ready(view).isEmpty }
    }

    private func ready(_ view: HostedView) -> [Int] { (0..<3).filter { view.isEnabled(accept($0)) } }

    /// A change that a card meets while it is busy or refused does not leave it old.
    func testARefusedCardIsCurrentAfterTheNextRefresh() async throws {
        let network = try await MediaPageNetwork([alone, alone]), refusal = "The target changed. Refresh and inspect the current version."
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(6)
            for item in 0..<2 { try await view.wait("loop \(item)") { view.isEnabled(self.accept(item)) } }
            network.contexts.add("context-2")
            for item in 0..<2 { try await view.press(accept(item)) }
            try await view.wait("two refusals") { view.texts.filter { $0 == refusal }.count >= 4 }
            XCTAssertTrue(network.decisions.values.isEmpty)
            try await view.press("Refresh round")
            let words = "The item changed, so your last press did not count."
            try await view.wait("the current takes, which say so") { !view.shows(refusal) && view.texts.filter { $0 == words }.count >= 4 }
            for item in 0..<2 {
                try await view.press(accept(item))
                try await view.wait("decision \(item)") { network.decisions.values.count == item + 1 }
            }
            XCTAssertFalse(view.shows(words), "The next press takes the reason away")
        }
    }

    /// The receipt of a decision comes late. Then the card shows the decision and offers the choices again.
    func testALateReceiptLeavesACardThatCanDecide() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.outcome.add("pending")
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(6)
            try await view.press(accept(0))
            try await view.wait("the open outcome") { view.isEnabled("Check receipt") && !view.shows(self.accept(0)) }
            network.outcome.add(nil)
            try await view.press("Check receipt")
            try await view.wait("the saved decision") { view.isEnabled("Accept ✓, " + MediaPageNetwork.name(0)) && !view.shows("Acknowledge receipt") }
        }
    }

    /// The owner decides in Closer look, leaves its receipt there and then decides again on the card.
    func testAReceiptOfCloserLookHoldsUpNoCard() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open { views, fixture in
            let view = views[0], entry = try InboxEntry(wire(["id": "item-0", "kind": "media", "project_id": "p", "project_name": "Media", "title": "Take",
                                                              "status": "open", "target_id": "target-0", "round_id": "round", "round_state": "open"]))
            fixture.device.permit(6)
            let review = try await MediaReview.read(fixture.client, entry: entry), choice = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            guard case .committed = try await choice.send(review: review, inspected: review.inspection, using: fixture.client) else { return XCTFail("Not decided") }
            try await view.press("Refresh round")
            try await view.wait("the decision of Closer look") { view.isEnabled("Accept ✓, " + MediaPageNetwork.name(0)) }
            try await view.press("Needs look, " + MediaPageNetwork.name(0))
            try await view.wait("the second decision") { view.shows("Needs look ✓, " + MediaPageNetwork.name(0)) }
            XCTAssertEqual(network.decisions.values.map { $0.fields["disposition"] }, ["accepted", "needs_look"])
        }
    }

    // MARK: In view

    /// The page scrolls first, and SwiftUI places the card a moment later without another scroll.
    func testAPictureLooksAgainWhenAViewAroundItMoves() async throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("place-\(UUID().uuidString).mp4")
        defer { try? FileManager.default.removeItem(at: url) }
        try await PageClip.movie(0).write(to: url)
        let scroll = NSScrollView(frame: CGRect(x: 0, y: 0, width: 400, height: 400)), document = NSView(frame: CGRect(x: 0, y: 0, width: 400, height: 4_000))
        let card = NSView(frame: CGRect(x: 0, y: 2_000, width: 400, height: 300)), canvas = TakeCanvas(frame: CGRect(x: 0, y: 0, width: 300, height: 300))
        let window = NSWindow(contentRect: scroll.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        (window.contentView, scroll.documentView) = (scroll, document)
        document.addSubview(card)
        card.addSubview(canvas)
        canvas.show(TakePicture(url: url, clock: TakeClock(), framesPerSecond: nil, paused: false, watched: false, sized: { _, _ in }, watch: { _ in },
                                finished: {}, failed: { XCTFail("\($0)") }))
        XCTAssertNil(canvas.shown)
        card.setFrameOrigin(NSPoint(x: 0, y: 50))
        for _ in 0..<100 where canvas.shown == nil { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertNotNil(canvas.shown, "The picture stands still in view")
        card.setFrameOrigin(NSPoint(x: 0, y: 2_000))
        XCTAssertFalse(canvas.holdsPictures)
    }

    /// With a waiting take the page is built again. Without one its cards stay, and their copies are gone.
    func testTheClosedWindowOpensWithPlayingTakes() async throws {
        for decided in [0, 2] {
            let network = try await MediaPageNetwork([alone, alone])
            try await network.open { views, fixture in
                fixture.device.permit(4)
                for item in 0..<decided { try await views[0].press(accept(item)) }
                try await views[0].wait("the decisions") { network.decisions.values.count == decided }
                views[0].close()
                try await assertTakesPlayAfterReopening(MediaPageNetwork.page(fixture), network)
            }
        }
    }

    private func assertTakesPlayAfterReopening(_ view: HostedView, _ network: MediaPageNetwork) async throws {
        defer { view.close() }
        try await view.wait("two takes") { self.playing(view).count == 2 }
        let before = network.downloads
        view.leave()
        try await Task.sleep(for: .milliseconds(600))
        view.comeBack()
        try await view.wait("both takes again") { self.playing(view).count == 2 && network.downloads >= before + 2 }
        XCTAssertFalse(view.shows("Retry"))
    }

    // MARK: Faults

    /// The faulty take says what is wrong and offers Retry only when it can help. The other card plays. The repaired file plays by itself.
    func testEveryFaultNamesItsReason() async throws {
        let good = try await PageClip.movie(0), damaged = NSMutableData(data: good), pictures = try XCTUnwrap(good.range(of: Data("mdat".utf8))).upperBound + 200
        let length = min(1_500, good.count - 1_200 - pictures)
        damaged.replaceBytes(in: NSRange(location: pictures, length: length), withBytes: [UInt8](repeating: 0xFF, count: length))
        let faults: [(name: String, bytes: Data, isNamed: Bool, text: String, canRetry: Bool)] = [
            ("another file", try await PageClip.movie(2), false, "The selected evidence changed", true),
            ("noise", Data((0..<20_000).map { UInt8(truncatingIfNeeded: $0 &* 31) }), true, "Cannot Open. This media may be damaged.", false),
            ("a cut file", good.prefix(good.count / 2), true, "Cannot Open. This media may be damaged.", false), ("damaged pictures", damaged as Data, true, "Cannot Decode. The media data could not be decoded. It may be damaged.", false),
            ("an empty file", Data(), true, "This file is empty.", false),
            ("a large clip", try await PageClip.movie(0, size: (1_920, 1_080)), true, "This clip is 1,920 × 1,080 pixels. A side can have at most 1,024 here.", false),
        ]
        for fault in faults {
            let network = try await MediaPageNetwork([alone, alone])
            network.faults.add((0, fault.bytes, fault.isNamed))
            try await network.open { views, _ in
                let view = views[0], next = fault.canRetry ? "“Take” did not load. Press Retry." : "“Take” cannot play here. Open it with Closer look."
                try await view.wait("the reason of \(fault.name)") { view.shows(next) && view.isEnabled(self.accept(1)) }
                XCTAssertTrue(view.shows(fault.text), "\(fault.name): \(view.texts)")
                XCTAssertEqual(view.shows("Retry"), fault.canRetry)
                XCTAssertFalse(view.isEnabled(accept(0)))
                XCTAssertEqual(view.views(TakeCanvas.self).count, 1, "A faulty take shows no still box")
                network.faults.add((0, nil, true))
                try await view.press(fault.canRetry ? "Retry" : "Refresh round")
                try await view.wait("the repaired take") { view.isEnabled(self.accept(0)) }
            }
        }
    }
}
