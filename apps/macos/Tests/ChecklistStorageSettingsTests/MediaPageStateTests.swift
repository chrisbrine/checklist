import AVKit
import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistStyle
@testable import ChecklistTransport

/// CL-824: what the page does while it scrolls, reloads, fails or is small.
final class MediaPageStateTests: MediaPageCase {
    func testFourteenTakesAreDecidedByScrollingAndOnlyThoseInViewHoldPictures() async throws {
        let network = try await MediaPageNetwork(Array(repeating: alone, count: 14))
        try await network.open(size: CGSize(width: 868, height: 636)) { views, fixture in
            let view = views[0]
            fixture.device.permit(40)
            try await view.wait("the first take") { !self.playing(view).isEmpty }
            let scroll = try self.page(view)
            for item in [0, 1, 7, 13] {
                try await self.scroll(scroll, in: view, to: self.accept(item))
                let held = view.views(TakeCanvas.self).filter(\.holdsPictures)
                XCTAssertTrue((1...3).contains(held.count), "\(held.count) takes hold pictures")
                XCTAssertTrue(held.allSatisfy { view.place($0).intersects(view.place(scroll)) }, "A take out of view holds pictures")
                try await view.press(self.accept(item))
                try await view.wait("decision \(item)") { network.decisions.values.last?.fields["item"] == "item-\(item)" }
            }
            XCTAssertEqual(network.decisions.values.count, 4)
        }
    }

    /// The next take is half in view for more than one loop. It counts only after it was wholly in view.
    func testATakePartlyInViewDoesNotCount() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open(size: CGSize(width: 868, height: 636)) { views, _ in
            let view = views[0]
            try await view.wait("the first watched loop") { view.isEnabled(self.accept(0)) }
            let scroll = try self.page(view)
            self.move(scroll, 300)
            try await view.wait("the next take") { self.playing(view).count == 2 }
            try await Task.sleep(for: .milliseconds(1_600))
            XCTAssertFalse(view.isEnabled(self.accept(1)))
            XCTAssertTrue(view.shows("Scroll until the whole picture is in view, then watch one full loop of “Take”."), "\(view.texts)")
            try await self.scroll(scroll, in: view, to: self.accept(1))
        }
    }

    /// The pictures that the owner sees from edge to edge.
    private func whole(_ view: HostedView, in scroll: NSScrollView) -> Bool {
        view.views(TakeCanvas.self).contains { view.place(scroll).insetBy(dx: -1, dy: -1).contains(view.place($0)) }
    }

    /// Goes down the page like the owner does, until something is in reach.
    private func scroll(_ scroll: NSScrollView, in view: HostedView, to button: String) async throws {
        for _ in 0..<300 where !view.isEnabled(button) {
            let end = ContinuousClock.now + .milliseconds(view.shows(button) && whole(view, in: scroll) ? 1_800 : 0)
            while ContinuousClock.now < end, !view.isEnabled(button) { try await Task.sleep(for: .milliseconds(40)) }
            if !view.isEnabled(button) { move(scroll, 60) }
            try await Task.sleep(for: .milliseconds(40))
        }
        XCTAssertTrue(view.isEnabled(button), "Not in reach by scrolling: \(view.texts.suffix(40))")
        XCTAssertTrue(whole(view, in: scroll), "No picture was wholly in view")
    }

    /// The take is replaced by a new target, or its original has a new digest on the same target.
    func testAReplacedOriginalNeedsItsOwnLoop() async throws {
        let other = try await PageClip.movie(3)
        for hasNewTarget in [true, false] {
            let network = try await MediaPageNetwork([alone, alone])
            try await network.open { views, fixture in
                let view = views[0]
                fixture.device.permit(4)
                try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) }
                if hasNewTarget { network.replaced.add(0) } else { network.faults.add((0, other, true)) }
                try await view.press("Refresh round")
                try await view.wait("the new original") { network.downloads == 3 }
                XCTAssertFalse(view.isEnabled(accept(0)), "The loop of the old original still counts")
                try await view.press(accept(0))
                try await view.wait("the decision of the new original") { network.decisions.values.count == 1 }
            }
        }
    }

    func testAFailedTakeSaysWhyAndRetryPlaysIt() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.failing.add("media_original_read")
        try await network.open { views, _ in
            let view = views[0]
            try await view.wait("the reason") { view.shows("Request refused · STORE_UNAVAILABLE") && view.shows("“Take” did not load. Press Retry.") }
            XCTAssertTrue(view.views(TakeCanvas.self).isEmpty, "A failed take shows no still box")
            network.failing.add(nil)
            for take in 1...2 {
                try await view.press("Retry")
                try await view.wait("playing take \(take)") { self.playing(view).count == take }
            }
            try await view.wait("the watched loops") { view.isEnabled(self.accept(0)) && view.isEnabled(self.accept(1)) }
        }
    }

    /// A press during a reload decides the take beside the button. The other window cannot decide it a second time.
    func testAReloadAndASecondWindowKeepTheDecisionWithItsTake() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open(windows: 2) { views, fixture in
            fixture.device.permit(8)
            for view in views { try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) } }
            network.slow.add("media_item_page")
            try await views[0].press("Refresh round")
            try await views[0].press(self.accept(0))
            try await views[0].wait("the decision") { network.decisions.values.count == 1 }
            XCTAssertEqual(network.decisions.values.first?.fields["item"], "item-0")
            try await views[1].press(self.accept(0))
            let refusals = ["The target changed. Refresh and inspect the current version.", "The item changed, so your last press did not count."]
            try await views[1].wait("the refusal in the other window") { refusals.contains(where: views[1].shows) }
            XCTAssertEqual(network.decisions.values.count, 1)
        }
    }

    func testAChangeThatEndsTheSendingSaysSoAndSendsNothing() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open { views, fixture in
            let view = views[0], text = "The round changed at that moment, so nothing was sent. Press again."
            fixture.device.permit(8)
            try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) }
            network.slow.add("media_item_get")
            try await view.press(self.accept(0))
            try await Task.sleep(for: .milliseconds(200))
            await fixture.client.invalidateProjections(project: "p")
            try await view.wait("the message") { view.shows(text) }
            XCTAssertTrue(network.decisions.values.isEmpty)
            network.slow.add(nil)
            try await view.press(self.accept(0))
            try await view.wait("the decision") { network.decisions.values.count == 1 && !view.shows(text) }
        }
    }

    /// The smallest window of the app, the largest text and a tall model sheet: each picture still comes into view as a whole.
    func testTheSmallestWindowReachesEveryPicture() async throws {
        let take = MediaPageNetwork.Take(suggestion: ("accepted", MediaPageNetwork.note), files: [("take", "take.mp4"), ("model_sheet", "sheet.png")])
        let network = try await MediaPageNetwork([take, take], sheet: (1_024, 1_536))
        try await network.open(size: CGSize(width: 600, height: 400), scale: 1.8) { views, _ in
            let view = views[0]
            try await view.wait("a take") { !view.views(TakeCanvas.self).isEmpty }
            let scroll = try self.page(view)
            for item in 0..<2 { try await self.scroll(scroll, in: view, to: "Keep, " + MediaPageNetwork.name(item)) }
            XCTAssertTrue(view.views(TakeCanvas.self).allSatisfy { $0.bounds.height <= scroll.contentView.bounds.height })
        }
    }

    func testAPausedPageSaysWhatToDoAndPlaysAgain() async throws {
        Self.isActive = false
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open { views, _ in
            let view = views[0]
            try await view.wait("the takes") { self.playing(view).count == 2 }
            try await view.press("Pause all takes")
            Self.isActive = true
            try await view.wait("the hint") { view.shows("Playback is paused. Press Play, then watch one full loop of “Take”.") }
            let frame = try XCTUnwrap(self.playing(view).first?.shown?.number)
            try await Task.sleep(for: .milliseconds(1_300))
            XCTAssertEqual(self.playing(view).first?.shown?.number, frame)
            XCTAssertFalse(view.isEnabled(self.accept(0)))
            try await view.press("Play all takes")
            try await view.wait("the watched loop") { view.isEnabled(self.accept(0)) }
        }
    }

    /// Before CL-824 every press raised an exception that the button swallowed, and no picture moved.
    func testPlayTogetherShowsMovingFramesOnEveryPress() async throws {
        let urls = [0, 1].map { FileManager.default.temporaryDirectory.appendingPathComponent("together-\($0)-\(UUID().uuidString).mp4") }
        defer { urls.forEach { try? FileManager.default.removeItem(at: $0) } }
        for (clip, url) in urls.enumerated() { try await PageClip.movie(clip).write(to: url) }
        let view = HostedView(MediaPlayback(urls: urls))
        defer { view.close() }
        try await view.wait("both players") { view.isEnabled("Play together") && view.views(AVPlayerView.self).count == 2 }
        let outputs = view.views(AVPlayerView.self).compactMap { player -> AVPlayerItemVideoOutput? in
            let output = AVPlayerItemVideoOutput(pixelBufferAttributes: nil)
            player.player?.isMuted = true
            player.player?.currentItem?.add(output)
            return output
        }
        for press in 1...3 {
            try await view.press("Play together")
            let films = outputs.map(Film.init)
            try await view.wait("moving frames after press \(press)") { films.map { $0.look() }.allSatisfy { $0 >= 5 } }
            try await view.wait("the end of the clips") { view.isEnabled("Play together") }
        }
    }
}

/// Counts the new frames that a player shows.
@MainActor
private final class Film {
    private let output: AVPlayerItemVideoOutput
    private var frames = 0

    init(_ output: AVPlayerItemVideoOutput) { self.output = output }

    func look() -> Int {
        let time = output.itemTime(forHostTime: CACurrentMediaTime())
        if output.hasNewPixelBuffer(forItemTime: time), output.copyPixelBuffer(forItemTime: time, itemTimeForDisplay: nil) != nil { frames += 1 }
        return frames
    }
}
