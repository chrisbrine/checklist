import AppKit
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistMedia
@testable import ChecklistStyle
@testable import ChecklistTransport

/// The windows of the tests never open, so they say here whether their pictures are seen.
/// Every page shows at least two cards and keeps the owner's notes, as in the app.
@MainActor
class MediaPageCase: XCTestCase {
    static var isActive = true
    let alone = MediaPageNetwork.Take()

    override func setUp() async throws {
        Self.isActive = true
        TakeSight.current = TakeSight(isSeen: { _ in true }, isActive: { _ in Self.isActive })
    }

    override func tearDown() async throws { TakeSight.current = TakeSight() }

    func playing(_ view: HostedView) -> [TakeCanvas] { view.views(TakeCanvas.self).filter { $0.shown != nil } }
    func accept(_ item: Int) -> String { "Accept, " + MediaPageNetwork.name(item) }
    func keep(_ item: Int) -> String { "Keep, " + MediaPageNetwork.name(item) }

    /// The note boxes from the top of the page down.
    func notes(_ view: HostedView) -> [NSTextField] { view.views(NSTextField.self).filter(\.isEditable) }

    func type(_ text: String, into field: NSTextField) {
        field.stringValue = text
        field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
    }

    /// What a group decision over the first two items would send, with the notes and the open decisions of this Mac.
    func group(notes: [OpaqueID: WatchValue] = [:], open: Set<OpaqueID> = []) throws -> MediaBulkPreview {
        let entries = (0..<2).map { ["item_id": "item-\($0)", "expected_revision": 3, "target_id": "target-\($0)", "review_basis_signature": fixtureDigest,
                                     "title": "Item \($0)", "disposition": "pending", "candidate_ids": ["candidate-\($0)"]] as [String: Any] }
        let client = try OwnerFixture { _, _, _ in false }.client
        let query = MediaBulkSelection(api: .init(client: client, project: "p"), round: "round", list: .null, explicit: nil, filter: .object([:]))
        return try MediaBulkPreview(snapshot: wire(["unpublished": 0, "entries": entries]), query: query,
                                    choice: .init(disposition: .accepted, note: "", undecidedOnly: true), drafts: notes, open: open)
    }

    func page(_ view: HostedView) throws -> NSScrollView {
        try XCTUnwrap(view.views(NSScrollView.self).max { $0.bounds.height < $1.bounds.height })
    }

    func move(_ scroll: NSScrollView, _ distance: CGFloat) {
        scroll.contentView.scroll(to: NSPoint(x: 0, y: scroll.contentView.bounds.minY + distance))
        scroll.reflectScrolledClipView(scroll.contentView)
    }
}

/// CL-824: the round page plays each take beside its decision. The tests look at the drawn pixels.
final class MediaPageTests: MediaPageCase {
    private let compared = MediaPageNetwork.Take(files: [("take", "take.mp4"), ("model_sheet", "sheet.png"), ("reference", "earlier.mp4")])

    /// A still box, a poster, a paused take or another file fails here.
    func testEachTakeInViewDrawsItsOwnMovingFrames() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open { views, _ in
            let view = views[0]
            try await view.wait("two takes in view") { self.playing(view).count >= 2 }
            let takes = playing(view).prefix(2).map { $0 }
            var frames: [[Drawn]] = [[], []], pages: [CGImage] = []
            let start = CACurrentMediaTime()
            while CACurrentMediaTime() - start < 2.5 {
                for (index, drawn) in takes.map({ Drawn($0) }).enumerated() where frames[index].last?.frame != drawn.frame { frames[index].append(drawn) }
                try await Task.sleep(for: .milliseconds(10))
            }
            XCTAssertEqual(frames.map { Set($0.map(\.clip)) }, [[0], [1]], "A take shows another file")
            for drawn in frames {
                XCTAssertGreaterThanOrEqual(drawn.count, 17, "The take does not move: \(drawn)")
                for (first, next) in zip(drawn, drawn.dropFirst()) { XCTAssertEqual(next.frame, (first.frame + 1) % 8, "\(drawn)") }
                XCTAssertEqual(try XCTUnwrap(drawn.dropFirst(9).first).time - drawn[1].time, 1, accuracy: 0.1, "One loop lasts one second")
            }
            for _ in 0..<3 { pages.append(try view.image()); try await Task.sleep(for: .milliseconds(180)) }
            let place = view.place(takes[0])
            XCTAssertNotEqual(try Self.crop(pages[0], place, view), try Self.crop(pages[1], place, view), "The page itself does not change")
            XCTAssertNotEqual(try Self.crop(pages[1], place, view), try Self.crop(pages[2], place, view))
        }
    }

    /// One press decides the take beside the button, and only after one whole loop in an active window.
    func testADecisionNeedsOneWholeLoopAndAppliesToItsTake() async throws {
        Self.isActive = false
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open { views, fixture in
            let view = views[0], accept = accept(0)
            fixture.device.permit(4)
            try await view.wait("the take") { !self.playing(view).isEmpty }
            try await Task.sleep(for: .milliseconds(1_500))
            XCTAssertFalse(view.isEnabled(accept), "A loop in an inactive window does not count")
            XCTAssertTrue(view.shows("Click this window, then watch one full loop of “Take”."), "\(view.texts)")
            Self.isActive = true
            NotificationCenter.default.post(name: NSApplication.didBecomeActiveNotification, object: nil)
            let start = CACurrentMediaTime()
            try await view.wait("the watched loop") { view.isEnabled(accept) }
            XCTAssertGreaterThan(CACurrentMediaTime() - start, 0.95, "Less than one loop was enough")
            XCTAssertFalse(view.shows("Click this window, then watch one full loop of “Take”."), "The reason goes away by itself")
            try await view.press(accept)
            try await view.wait("the saved decision") { network.decisions.values.count == 1 && view.shows("Accept ✓, " + MediaPageNetwork.name(0)) }
            let sent = try XCTUnwrap(network.decisions.values.first)
            XCTAssertEqual(sent.method, "media_decide")
            XCTAssertEqual(sent.fields, ["item": "item-0", "disposition": "accepted", "note": "", "winner": "candidate-0", "suggestion": ""])
        }
    }

    func testKeepAdoptsExactlyTheSuggestion() async throws {
        for disposition in ["accepted", "needs_look", "changes_requested"] {
            let take = MediaPageNetwork.Take(suggestion: (disposition, MediaPageNetwork.note))
            let network = try await MediaPageNetwork([take, alone])
            try await network.open { views, fixture in
                let view = views[0], keep = keep(0)
                fixture.device.permit(4)
                try await view.wait("the note of the suggestion") { view.shows(MediaPageNetwork.note) }
                XCTAssertFalse(view.texts.contains { $0.contains("Recorded worker") })
                XCTAssertTrue(view.texts.contains { $0.contains("the agent that prepared this round") }, "\(view.texts)")
                XCTAssertFalse(view.isEnabled(keep), "A suggestion does not replace watching")
                XCTAssertTrue(network.decisions.values.isEmpty)
                try await view.press(keep)
                try await view.wait("the kept suggestion") { network.decisions.values.count == 1 }
                let sent = try XCTUnwrap(network.decisions.values.first)
                XCTAssertEqual(sent.method, "media_adopt_suggestion")
                XCTAssertEqual(sent.fields, ["item": "item-0", "disposition": disposition, "note": "", "winner": "", "suggestion": "suggestion-0"])
            }
        }
    }

    func testAChangedNoteIsTheOwnersOwnDecision() async throws {
        let network = try await MediaPageNetwork([.init(suggestion: ("accepted", MediaPageNetwork.note)), alone])
        try await network.open { views, fixture in
            let view = views[0]
            fixture.device.permit(4)
            try await view.wait("the watched loop") { view.isEnabled(self.keep(0)) }
            type("The arms jump.", into: notes(view)[0])
            try await view.press("Accept (suggested), " + MediaPageNetwork.name(0))
            try await view.wait("the decision") { network.decisions.values.count == 1 }
            let sent = try XCTUnwrap(network.decisions.values.first)
            XCTAssertEqual(sent.method, "media_decide")
            XCTAssertEqual(sent.fields, ["item": "item-0", "disposition": "accepted", "note": "The arms jump.", "winner": "candidate-0", "suggestion": ""])
        }
    }

    func testClearFlagRemovesTheAdviceAndItsNoteAndDecidesNothing() async throws {
        let network = try await MediaPageNetwork([.init(suggestion: ("needs_look", MediaPageNetwork.note)), alone])
        try await network.open { views, fixture in
            let view = views[0], flag = "Clear flag, " + MediaPageNetwork.name(0)
            fixture.device.permit(2)
            try await view.wait("the note of the flag") { view.shows(MediaPageNetwork.note) }
            try await view.press(flag)
            try await view.wait("the cleared card") { !view.shows(MediaPageNetwork.note) && !view.isEnabled(flag) && view.isEnabled(self.accept(0)) }
            XCTAssertEqual(fixture.requests("/v1/commands/media_suggestion_dismiss").count, 1)
            XCTAssertTrue(network.decisions.values.isEmpty)
        }
    }

    /// The earlier take wins over the model sheet, stands beside the take at the same size and runs in step with it.
    func testTheEarlierTakePlaysInStepBesideTheTake() async throws {
        let network = try await MediaPageNetwork([compared, alone])
        try await network.open(size: CGSize(width: 868, height: 850)) { views, _ in
            let view = views[0]
            try await view.wait("four pictures") { self.playing(view).count == 4 }
            let pictures = view.views(TakeCanvas.self).prefix(3).sorted { view.place($0).minX < view.place($1).minX }.sorted { $0.bounds.width > $1.bounds.width }
            XCTAssertEqual(pictures[0].bounds.size, pictures[1].bounds.size)
            XCTAssertGreaterThanOrEqual(pictures[0].bounds.width, 380)
            XCTAssertLessThan(pictures[2].bounds.width, 120, "The model sheet stays reachable as a small picture")
            for _ in 0..<60 {
                let left = Drawn(pictures[0]), right = Drawn(pictures[1])
                XCTAssertEqual([left.clip, right.clip], [0, 1])
                XCTAssertLessThanOrEqual(min((left.frame - right.frame + 8) % 8, (right.frame - left.frame + 8) % 8), 1, "Out of step")
                try await Task.sleep(for: .milliseconds(25))
            }
            XCTAssertTrue(view.shows("New take") && view.shows("Earlier take") && view.shows("Model sheet"))
        }
    }

    /// What a picture draws now: the clip by its background, the frame by its white bar.
    struct Drawn {
        let time = CACurrentMediaTime()
        let frame: Int
        let clip: Int

        @MainActor init(_ picture: TakeCanvas) {
            var pixels = [UInt8](repeating: 0, count: 32 * 32 * 4)
            pixels.withUnsafeMutableBytes { raw in
                let context = CGContext(data: raw.baseAddress, width: 32, height: 32, bitsPerComponent: 8, bytesPerRow: 128,
                                        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
                context?.scaleBy(x: 32 / max(picture.bounds.width, 1), y: 32 / max(picture.bounds.height, 1))
                if let context { picture.layer?.render(in: context) }
            }
            func green(_ x: Int, _ y: Int) -> Double { Double(pixels[(y * 32 + x) * 4 + 1]) / 255 }
            let bars: [Double] = (0..<8).map { green($0 * 4 + 2, 16) }
            frame = bars.firstIndex(of: bars.max() ?? 0) ?? -1
            let shade = green(16, 2), distances: [Double] = PageClip.drawnShades.map { abs($0 - shade) }
            clip = distances.firstIndex(of: distances.min() ?? 0) ?? -1
        }
    }

    private static func crop(_ page: CGImage, _ place: CGRect, _ view: HostedView) throws -> Data {
        let scale = CGFloat(page.width) / view.width
        let area = CGRect(x: place.minX * scale, y: place.minY * scale, width: place.width * scale, height: place.height * scale)
        return try XCTUnwrap(NSBitmapImageRep(cgImage: XCTUnwrap(page.cropping(to: area))).tiffRepresentation)
    }
}
