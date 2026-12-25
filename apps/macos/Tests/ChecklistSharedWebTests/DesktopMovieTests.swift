import AppKit
import WebKit
import AVFoundation
import XCTest
@testable import ChecklistSharedWeb

final class DesktopMovieTests: XCTestCase {
    func testQuickTimeProResFramesAndCancellation() async throws {
        let movie = FileManager.default.temporaryDirectory.appending(path: "desktop-test-\(UUID()).mov")
        defer { DesktopTestMovie.retire(movie) }
        try await DesktopTestMovie.write(movie, proRes: true)
        let first = try await DesktopFrame.decodeMovie(movie, at: 0)
        let next = try await DesktopFrame.decodeMovie(movie, at: 125_000)
        XCTAssertEqual(first["width"] as? Int, 64)
        XCTAssertEqual(first["height"] as? Int, 64)
        XCTAssertEqual(first["durationUs"] as? Int, 125_000)
        XCTAssertEqual(next["timeUs"] as? Int, 125_000)
        let a = try XCTUnwrap(Data(base64Encoded: first["bytes"] as? String ?? ""))
        let b = try XCTUnwrap(Data(base64Encoded: next["bytes"] as? String ?? ""))
        XCTAssertEqual(a.count, 64 * 64 * 4)
        XCTAssertLessThan(a[0], b[0])
        XCTAssertEqual(a[3], 255)
        let cancelled = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await DesktopFrame.decodeMovie(movie, at: 0)
        }
        do { _ = try await cancelled.value; XCTFail("A cancelled decoder produced a frame") }
        catch { XCTAssertTrue(error is CancellationError) }
    }

}

enum DesktopTestMovie {
    static func retire(_ movie: URL) {
        let trash = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".Trash")
        do { try FileManager.default.moveItem(at: movie, to: trash.appending(path: movie.lastPathComponent)) }
        catch { XCTFail("Could not retire movie fixture") }
    }

    static func write(_ url: URL, proRes: Bool) async throws {
        let writer = try AVAssetWriter(outputURL: url, fileType: proRes ? .mov : .mp4)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: proRes ? AVVideoCodecType.proRes422 : .h264, AVVideoWidthKey: 64, AVVideoHeightKey: 64,
        ])
        let frames = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: nil)
        writer.add(input)
        guard writer.startWriting() else { throw CocoaError(.fileWriteUnknown) }
        writer.startSession(atSourceTime: .zero)
        for index in 0...1 {
            let deadline = ContinuousClock.now + .seconds(3)
            while !input.isReadyForMoreMediaData && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(2))
            }
            let frame = try pixelBuffer(shade: index == 0 ? 32 : 225)
            guard frames.append(frame, withPresentationTime: CMTime(value: Int64(index), timescale: 8)) else {
                throw CocoaError(.fileWriteUnknown)
            }
        }
        input.markAsFinished()
        writer.endSession(atSourceTime: CMTime(value: 2, timescale: 8))
        await writer.finishWriting()
        XCTAssertEqual(writer.status, .completed)
    }

    private static func pixelBuffer(shade: UInt8) throws -> CVPixelBuffer {
        var result: CVPixelBuffer?
        CVPixelBufferCreate(nil, 64, 64, kCVPixelFormatType_32BGRA, nil, &result)
        let buffer = try XCTUnwrap(result)
        CVPixelBufferLockBaseAddress(buffer, [])
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        let pixels = try XCTUnwrap(CVPixelBufferGetBaseAddress(buffer))
        memset(pixels, Int32(shade), CVPixelBufferGetDataSize(buffer))
        return buffer
    }
}

/// WebKit defers media I/O while detached. Let it draw into a window outside
/// every screen without activating it or accepting input.
@MainActor final class MovieWindow: NSWindow {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
    override var occlusionState: OcclusionState { [.visible] }

    func host(_ page: WKWebView) throws {
        setFrameOrigin(NSPoint(x: (NSScreen.screens.map { $0.frame.minX }.min() ?? 0) - 6000, y: -6000))
        level = .init(rawValue: Int(CGWindowLevelForKey(.desktopWindow)) - 10)
        isReleasedWhenClosed = false
        ignoresMouseEvents = true
        collectionBehavior = [.ignoresCycle, .stationary]
        guard !NSScreen.screens.contains(where: { frame.intersects($0.frame) }) else { throw CocoaError(.featureUnsupported) }
        contentView = page
        orderBack(nil)
        XCTAssertFalse(isKeyWindow)
    }
}
