import AVFoundation
import ImageIO
import VideoToolbox

/// One picture of a take. `seconds` is how long it stays.
package struct TakeFrame: @unchecked Sendable {
    package let image: CGImage
    package let number: Int
    package let seconds: Double
    package var isLast = false
}

/// Reads the pictures of a verified original in order and starts again at its end, away from the main thread.
/// A short clip is decoded once and stays in memory. A longer one is decoded again in each loop, a few pictures ahead.
package actor TakeReel {
    private struct Picture {
        let image: CGImage
        let time: Double
    }

    private enum Source {
        case movie(AVURLAsset, AVAssetTrack, upright: AVVideoComposition?, end: Double)
        case images(CGImageSource)
    }

    private final class ReaderBox: @unchecked Sendable {
        private let lock = NSLock()
        private var reader: AVAssetReader?

        var current: AVAssetReader? {
            lock.lock(); defer { lock.unlock() }
            return reader
        }

        func replace(_ next: AVAssetReader?) {
            lock.lock()
            let previous = reader
            reader = next
            lock.unlock()
            if previous !== next { previous?.cancelReading() }
        }

        func cancel() { replace(nil) }
    }

    private static let heldBytes = 32 * 1024 * 1024
    private static let imageEdge = 2_048

    nonisolated let size: CGSize
    package nonisolated let isStill: Bool
    private let source: Source
    private let readerBox = ReaderBox()
    private var output: AVAssetReaderOutput?
    private var pending: Picture?
    private var number = 0
    private var loop: [TakeFrame]? = []
    private var held: [TakeFrame] = []
    // Decoding blocks its thread, so it does not run on the shared ones.
    private nonisolated let queue = DispatchSerialQueue(label: "org.checklist.take")
    package nonisolated var unownedExecutor: UnownedSerialExecutor { queue.asUnownedSerialExecutor() }

    private init(_ source: Source, size: CGSize, isStill: Bool) {
        self.source = source
        self.size = size
        self.isStill = isStill
    }

    deinit {
        readerBox.cancel()
    }

    package static func open(_ url: URL, limit: MediaPlaybackBudget.Limit = MediaPlaybackBudget.group) async throws -> TakeReel {
        switch TakeKind(name: url.lastPathComponent) {
        case .movie: try await movie(url, limit: limit)
        case .image: try images(url, limit: limit)
        case nil: throw MediaPlaybackBudget.Refusal.decoding
        }
    }

    private static func movie(_ url: URL, limit: MediaPlaybackBudget.Limit) async throws -> TakeReel {
        let asset = try await MediaPlaybackBudget.prepare(url, limit: limit).asset
        guard let track = try await asset.loadTracks(withMediaType: .video).first else { throw MediaPlaybackBudget.Refusal.decoding }
        let (size, turn, range) = try await track.load(.naturalSize, .preferredTransform, .timeRange)
        let upright = turn.isIdentity ? nil : try await AVVideoComposition.videoComposition(withPropertiesOf: asset)
        let shape = CGRect(origin: .zero, size: size).applying(turn).size
        return TakeReel(.movie(asset, track, upright: upright, end: range.end.seconds), size: shape, isStill: false)
    }

    private static func images(_ url: URL, limit: MediaPlaybackBudget.Limit) throws -> TakeReel {
        let bytes = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
        guard bytes > 0 else { throw MediaPlaybackBudget.Refusal.empty }
        guard bytes <= limit.bytesPerTake else { throw MediaPlaybackBudget.Refusal.size(bytes, over: limit.bytesPerTake) }
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil), let first = image(source, 0) else {
            throw MediaPlaybackBudget.Refusal.decoding
        }
        return TakeReel(.images(source), size: CGSize(width: first.width, height: first.height),
                        isStill: CGImageSourceGetCount(source) == 1)
    }

    /// The next pictures, without an end. `again` starts with the first one.
    package func next(_ count: Int, again: Bool = false) throws -> [TakeFrame] {
        if again {
            stopReading()
            (pending, number, loop) = (nil, 0, [])
        }
        return try (0..<count).map { _ in try next() }
    }

    private func stopReading() {
        readerBox.cancel()
        output = nil
    }

    private func next() throws -> TakeFrame {
        if !held.isEmpty {
            defer { number = (number + 1) % held.count }
            return held[number]
        }
        let frame = switch source {
        case .movie(let asset, let track, let upright, let end): try movieFrame(asset, track, upright, end)
        case .images(let source): try imageFrame(source)
        }
        hold(frame)
        number = frame.isLast ? 0 : number + 1
        return frame
    }

    private func hold(_ frame: TakeFrame) {
        loop?.append(frame)
        guard let all = loop else { return }
        if all.count * frame.image.width * frame.image.height * 4 > Self.heldBytes {
            loop = nil
        } else if frame.isLast {
            held = all
            loop = nil
            stopReading()
        }
    }

    private func movieFrame(_ asset: AVURLAsset, _ track: AVAssetTrack, _ upright: AVVideoComposition?, _ end: Double) throws -> TakeFrame {
        if readerBox.current == nil {
            try start(asset, track, upright)
            pending = try decode()
        }
        guard let picture = pending else { throw MediaPlaybackBudget.Refusal.decoding }
        pending = try decode()
        let next = pending?.time ?? end
        if pending == nil { stopReading() }
        return TakeFrame(image: picture.image, number: number, seconds: min(max(next - picture.time, 1 / 120), 60), isLast: pending == nil)
    }

    private func start(_ asset: AVURLAsset, _ track: AVAssetTrack, _ upright: AVVideoComposition?) throws {
        let pixels = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA]
        let reader = try AVAssetReader(asset: asset), output: AVAssetReaderOutput
        if let upright {
            let turned = AVAssetReaderVideoCompositionOutput(videoTracks: [track], videoSettings: pixels)
            turned.videoComposition = upright
            output = turned
        } else { output = AVAssetReaderTrackOutput(track: track, outputSettings: pixels) }
        output.alwaysCopiesSampleData = false
        guard reader.canAdd(output) else { throw MediaPlaybackBudget.Refusal.decoding }
        reader.add(output)
        guard reader.startReading() else { throw reader.error ?? MediaPlaybackBudget.Refusal.decoding }
        readerBox.replace(reader)
        self.output = output
    }

    private func decode() throws -> Picture? {
        while let sample = output?.copyNextSampleBuffer() {
            guard let buffer = CMSampleBufferGetImageBuffer(sample) else { continue }
            var image: CGImage?
            VTCreateCGImageFromCVPixelBuffer(buffer, options: nil, imageOut: &image)
            guard let image else { throw MediaPlaybackBudget.Refusal.decoding }
            return Picture(image: image, time: CMSampleBufferGetPresentationTimeStamp(sample).seconds)
        }
        if readerBox.current?.status == .failed { throw readerBox.current?.error ?? MediaPlaybackBudget.Refusal.decoding }
        return nil
    }

    private func imageFrame(_ source: CGImageSource) throws -> TakeFrame {
        guard let image = Self.image(source, number) else { throw MediaPlaybackBudget.Refusal.decoding }
        return TakeFrame(image: image, number: number, seconds: isStill ? 1 : EvidenceFramePreview.delay(of: source, at: number),
                         isLast: number == CGImageSourceGetCount(source) - 1)
    }

    private static func image(_ source: CGImageSource, _ index: Int) -> CGImage? {
        CGImageSourceCreateThumbnailAtIndex(source, index, [
            kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceThumbnailMaxPixelSize: imageEdge,
            kCGImageSourceCreateThumbnailWithTransform: true, kCGImageSourceShouldCacheImmediately: true,
        ] as CFDictionary)
    }
}
