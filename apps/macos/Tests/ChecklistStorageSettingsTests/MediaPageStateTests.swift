import AVKit
import ChecklistTestViews
import XCTest
@testable import ChecklistStyle
@testable import ChecklistTransport

/// The native inspector still plays both clips.
final class MediaPageStateTests: MediaPageCase {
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
