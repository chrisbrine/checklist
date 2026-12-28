import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistStyle
@testable import ChecklistTransport

/// The native preview must follow the visibility of its containing view.
final class MediaPageFollowTests: MediaPageCase {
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
}
