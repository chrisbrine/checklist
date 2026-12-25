import AVKit
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistStyle

/// CL-876: a round of still pictures shows them at once, side by side, with nothing to open first.
final class MediaPageStillTests: MediaPageCase {
    private static let looks = ["Old master oils", "Painted theater", "Storybook watercolor"]
    private let looks = MediaPageNetwork.Take(files: MediaPageStillTests.looks.map { ("front", $0 + ".png") } + [("approved", "goblin_v3.png")])
    private let single = MediaPageNetwork.Take(suggestion: ("accepted", "Reads as paint."), files: [("front", "goblin-oils.png"), ("approved", "goblin_v3.png")])

    private func open(_ takes: [MediaPageNetwork.Take], state: String = "open", size: CGSize = CGSize(width: 1_000, height: 900),
                      _ test: (HostedView, MediaPageNetwork, OwnerFixture) async throws -> Void) async throws {
        let network = try await MediaPageNetwork(takes, sheet: (1_024, 1_024), stills: state)
        try await network.open(size: size) { views, fixture in try await test(views[0], network, fixture) }
    }

    /// The server lists the candidates by ID, so their order differs from item to item.
    func testTheSameLooksStandInTheSameOrderOnEveryCard() async throws {
        let turned = MediaPageNetwork.Take(files: Array(looks.files.prefix(3).reversed()) + looks.files.suffix(1))
        try await open([looks, turned], size: CGSize(width: 1_000, height: 1_600)) { view, _, _ in
            try await view.wait("both items") { self.playing(view).count == 8 }
            let names = view.texts.filter((Self.looks + ["Approved image"]).contains)
            XCTAssertEqual(names, [Self.looks, ["Approved image"], Self.looks, ["Approved image"]].flatMap { $0 }, "\(view.texts)")
        }
    }

    func testAllLooksAndTheApprovedPictureStandInOneRowAndOnePressPicksOne() async throws {
        try await open([looks, looks]) { view, network, fixture in
            fixture.device.permit(4)
            try await view.wait("the pictures of the first item") { self.playing(view).count >= 4 }
            let places = view.views(TakeCanvas.self).prefix(4).map(view.place)
            XCTAssertEqual(Set(places.map { $0.minY.rounded() }).count, 1, "The pictures are not in one row: \(places)")
            XCTAssertEqual(Set(places.map { $0.width.rounded() }).count, 1)
            XCTAssertGreaterThanOrEqual(places[0].width, 180)
            for name in Self.looks + ["Approved image"] { XCTAssertTrue(view.shows(name), "\(name) in \(view.texts)") }
            let pick = "Pick Painted theater, Item 0"
            try await view.wait("the look at all pictures") { view.isEnabled(pick) }
            try await view.press(pick)
            try await view.wait("the decision") { network.decisions.values.count == 1 }
            let sent = try XCTUnwrap(network.decisions.values.first)
            XCTAssertEqual(sent.method, "media_decide")
            XCTAssertEqual(sent.fields, ["item": "item-0", "disposition": "accepted", "note": "", "winner": "candidate-0-1", "suggestion": ""])
        }
    }

    /// The owner sees the title, the pictures and the decision. Everything else waits behind Options.
    func testThePageShowsNoControlsUntilTheOwnerAsks() async throws {
        try await open([single, single]) { view, _, _ in
            try await view.wait("the pictures") { self.playing(view).count >= 4 }
            let hidden = ["Pause all takes", "Item comparison", "New round…", "Keep selected…", "Refresh round", "Inspect original", "Pause", "Selected", "Keep, Item 0"]
            for name in hidden { XCTAssertFalse(view.shows(name) || view.isEnabled(name), "\(name) in \(view.texts)") }
            XCTAssertTrue(view.shows("Pick a look"))
            XCTAssertLessThanOrEqual(try page(view).contentView.bounds.minY, 1, "The page starts below its title")
            XCTAssertFalse(view.texts.contains { $0.contains(fixtureDigest) || $0.contains("Version") }, "\(view.texts)")
            try await view.press("Options")
            try await view.wait("the options") { view.isEnabled("Item comparison") && view.isEnabled("New round…") }
            try await view.press("Item comparison")
            try await view.press("Back to cards")
            try await view.press("Hide options")
            try await view.wait("the simple page") { !view.isEnabled("Item comparison") && !self.playing(view).isEmpty }
        }
    }

    func testEqualFileNamesGiveNumbersAndTheSuggestionNamesItsPicture() async throws {
        let same = MediaPageNetwork.Take(files: [("front", "Goblin card.png"), ("front", "Goblin card.png")])
        let network = try await MediaPageNetwork([same, looks], sheet: (1_024, 1_024), stills: "open")
        network.advice.add(.init(item: 0, disposition: "accepted", note: "The second.", winner: "candidate-0-1"))
        try await network.open(size: CGSize(width: 1_000, height: 900)) { views, fixture in
            let view = views[0]
            fixture.device.permit(4)
            try await view.wait("the look at the pictures") { view.isEnabled("Pick Candidate 2 (suggested), Item 0") }
            XCTAssertFalse(view.isEnabled("Pick Goblin card, Item 0"))
            try await view.press("Pick Candidate 2 (suggested), Item 0")
            try await view.wait("the decision") { network.decisions.values.count == 1 }
            XCTAssertEqual(network.decisions.values.first?.fields["suggestion"], "corrected")
        }
    }

    /// With Reduce Motion the page starts paused. A still picture has no Play button, so it must count anyway.
    func testAPausedPageDoesNotKeepAStillPictureFromTheDecision() async throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("still-\(UUID().uuidString).png")
        defer { try? FileManager.default.removeItem(at: url) }
        try PageClip.sheet(width: 64, height: 64).write(to: url)
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 200, height: 200), styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let canvas = TakeCanvas(frame: CGRect(x: 0, y: 0, width: 200, height: 200)), seen = expectation(description: "The picture counts")
        window.contentView?.addSubview(canvas)
        var isStill: Bool?
        canvas.show(TakePicture(url: url, clock: TakeClock(), framesPerSecond: nil, paused: true, watched: false, sized: { isStill = $1 },
                                watch: { XCTAssertNotEqual($0, .paused) }, finished: { seen.fulfill(); canvas.stop() }, failed: { XCTFail("\($0)") }))
        await fulfillment(of: [seen], timeout: 5)
        XCTAssertEqual(isStill, true)
    }

    /// A video of its own length has sound, so it waits for one press that starts it together with the one beside it.
    func testVideosWaitForOnePressAndPlayTogether() async throws {
        let video = MediaPageNetwork.Take(files: [("front", "trailer.mp4"), ("approved", "earlier.mp4")])
        try await open([video, video]) { view, network, fixture in
            fixture.device.permit(4)
            @MainActor func players() -> [AVPlayer] { view.views(AVPlayerView.self).sorted { view.place($0).minX < view.place($1).minX }.compactMap(\.player) }
            try await view.wait("four videos") { players().count == 4 }
            XCTAssertTrue(playing(view).isEmpty, "A video with sound does not loop by itself")
            XCTAssertTrue(players().allSatisfy { $0.rate == 0 })
            XCTAssertEqual(players().filter(\.isMuted).count, 2, "Only the new video of each card has sound")
            XCTAssertFalse(view.isEnabled("Accept, Item 0"))
            try await view.wait("the reason") { view.shows("Playback is paused. Press Play, then watch “New take”.") }
            try await view.wait("the ready card") { view.isEnabled("Play") }
            try await view.press("Play")
            try await view.wait("the played videos") { view.isEnabled("Accept, Item 0") }
            XCTAssertFalse(view.isEnabled("Accept, Item 1"), "The other card did not play")
            try await view.press("Accept, Item 0")
            try await view.wait("the decision") { network.decisions.values.count == 1 }
        }
    }

    func testAVideoThatLeftTheScreenWaitsForANewPress() async throws {
        let video = MediaPageNetwork.Take(files: [("front", "trailer.mp4"), ("approved", "earlier.mp4")])
        try await open([video, video]) { view, _, fixture in
            fixture.device.permit(4)
            @MainActor func running() -> Bool { view.views(AVPlayerView.self).contains { ($0.player?.rate ?? 0) != 0 } }
            try await view.wait("the ready card") { view.isEnabled("Play") }
            XCTAssertGreaterThanOrEqual(view.views(AVPlayerView.self).filter { $0.player != nil }.count, 2, "Play waits for both videos")
            try await view.press("Play")
            try await view.wait("the running videos", until: running)
            view.leave()
            try await Task.sleep(for: .milliseconds(200))
            view.comeBack()
            try await view.wait("the ready card again") { view.isEnabled("Play") }
            for _ in 0..<20 {
                XCTAssertFalse(running(), "A video starts without a press")
                try await Task.sleep(for: .milliseconds(25))
            }
        }
    }

    /// Filters are set under Options. The simple page never leaves an item out.
    func testASavedFilterHidesNothingOnTheSimplePage() async throws {
        var saved = MediaListOptions()
        saved.suggestions = .has
        UserDefaults.standard.set(try JSONEncoder().encode(saved), forKey: "media-list:p:video")
        defer { UserDefaults.standard.removeObject(forKey: "media-list:p:video") }
        try await open([single, single]) { view, _, fixture in
            try await view.wait("the pictures") { self.playing(view).count >= 4 }
            let filter = { URLComponents(string: "?" + (fixture.requests("/v1/queries/media_item_page").last?.query ?? ""))?.queryItems?.first { $0.name == "filter" }?.value }
            let none = filter()
            XCTAssertFalse(view.shows("A filter is on."))
            let text = none.flatMap { Data(base64Encoded: $0.padding(toLength: ($0.count + 3) / 4 * 4, withPad: "=", startingAt: 0)) }.map { String(decoding: $0, as: UTF8.self) }
            XCTAssertEqual(text?.contains("has_agent_suggestion"), false, text ?? "no filter value")
            try await view.press("Options")
            try await view.wait("the filter") { view.shows("A filter is on.") && filter() != none }
            try await view.press("Show all")
            try await view.wait("no filter") { !view.shows("A filter is on.") && filter() == none }
        }
    }

    func testARoundWithoutItemsSaysWhy() async throws {
        for (state, notice) in [("draft", "Nothing to review yet. The agent is still adding files"), ("open", "This review has no items")] {
            try await open([], state: state) { view, _, _ in
                try await view.wait("the reason") { view.shows(notice) }
                XCTAssertTrue(view.shows("Pick a look") && view.isEnabled("Options"), "\(view.texts)")
            }
        }
    }
}

extension MediaPageNetwork {
    /// Like the round of the card fronts in HEIR-1137.
    static func stillRound(_ state: String, isVideo: Bool) -> [String: Any] {
        ["id": "round", "project_id": "p", "type_id": "video", "title": "Pick a look", "state": state, "revision": 2,
         "observed_context_token": "context", "attention": [[String: Any]](), "manifest": ["id": "manifest", "digest": fixtureDigest],
         "type_revision": ["schema": [
            "layout": ["kind": isVideo ? "video_compare" : "image_compare", "review_in_draft": true, "primary_slot_id": "front", "reference_slot_ids": ["approved"]],
            "slots": [["id": "front", "label": "Card front", "kind": "image"], ["id": "approved", "label": "Approved image", "kind": "image"]],
            "fields": [["id": "card"]],
         ]]]
    }
}
