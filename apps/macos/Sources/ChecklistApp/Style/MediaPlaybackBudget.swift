import AVKit
import Foundation
import UniformTypeIdentifiers

package enum MediaPlaybackBudget {
    package static let comparison = Limit(takes: 2, bytesPerTake: 500 * 1024 * 1024, aggregateBytes: 1024 * 1024 * 1024,
                                  pixels: 3840 * 2160, edge: 8192)
    package static let group = Limit(takes: 8, bytesPerTake: 32 * 1024 * 1024, aggregateBytes: 256 * 1024 * 1024,
                             pixels: 8 * 512 * 512, edge: 1024)

    package struct Limit: Sendable {
        package let takes: Int
        let bytesPerTake: Int
        let aggregateBytes: Int
        let pixels: Int
        let edge: Int
    }

    struct Dimensions: Sendable {
        let width: Double
        let height: Double
        let frames: Double

        func permitted(_ budget: Limit) -> Bool {
            width.isFinite && height.isFinite && frames.isFinite && width > 0 && height > 0 &&
                width <= Double(budget.edge) && height <= Double(budget.edge) &&
                width * height <= Double(min(budget.pixels, 3840 * 2160)) && frames > 0 && frames <= 36_000
        }
    }

    enum Refusal: LocalizedError {
        case localFile, decoding, duration, dimensions, capacity, timeout

        var errorDescription: String? {
            switch self {
            case .localFile: "The verified original is unavailable for local playback."
            case .decoding: "macOS cannot play this format."
            case .duration: "This original exceeds the playback duration limit."
            case .dimensions: "This video exceeds the playback resolution or frame limit."
            case .capacity: "These originals exceed the comparison playback limit."
            case .timeout: "The macOS decoder did not respond within 15 seconds."
            }
        }
    }

    struct Take: Sendable {
        let asset: AVURLAsset
        let bytes: Int
        let pixels: Int
    }

    static func kind(_ url: URL) -> AVMediaType? {
        guard url.isFileURL, let type = UTType(filenameExtension: url.pathExtension) else { return nil }
        if type.conforms(to: .movie) { return .video }
        if type.conforms(to: .audio) { return .audio }
        return nil
    }

    static func prepare(_ url: URL, limit: Limit) async throws -> Take {
        guard let kind = kind(url) else { throw Refusal.localFile }
        let values = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
        guard values.isRegularFile == true, let size = values.fileSize, size > 0 else { throw Refusal.localFile }
        guard size <= limit.bytesPerTake else { throw Refusal.capacity }
        let asset = AVURLAsset(url: url)
        let pixels = try await withTaskCancellationHandler {
            try await withThrowingTaskGroup(of: Int.self) { tasks in
                tasks.addTask { try await measure(asset, kind: kind, limit: limit) }
                tasks.addTask {
                    try await Task.sleep(for: .seconds(15))
                    asset.cancelLoading()
                    throw Refusal.timeout
                }
                defer { tasks.cancelAll() }
                guard let first = try await tasks.next() else { throw CancellationError() }
                return first
            }
        } onCancel: { asset.cancelLoading() }
        try Task.checkCancellation()
        return Take(asset: asset, bytes: size, pixels: pixels)
    }

    private static func measure(_ asset: AVURLAsset, kind: AVMediaType, limit: Limit) async throws -> Int {
        let (playable, time) = try await asset.load(.isPlayable, .duration)
        guard playable, time.seconds.isFinite, time.seconds > 0 else { throw Refusal.decoding }
        guard time.seconds <= (kind == .video ? 600 : 1_800) else { throw Refusal.duration }
        let video = try await asset.loadTracks(withMediaType: .video)
        if kind == .audio {
            guard video.isEmpty, try await !asset.loadTracks(withMediaType: .audio).isEmpty else { throw Refusal.decoding }
            return 0
        }
        guard !video.isEmpty else { throw Refusal.decoding }
        return try await pixels(for: video, duration: time.seconds, limit: limit)
    }

    private static func pixels(for tracks: [AVAssetTrack], duration: Double, limit: Limit) async throws -> Int {
        var maximum = 0
        for track in tracks {
            let (size, rate) = try await track.load(.naturalSize, .nominalFrameRate)
            let measured = Dimensions(width: abs(size.width), height: abs(size.height),
                                      frames: (Double(rate) * duration).rounded(.up))
            guard measured.permitted(limit) else { throw Refusal.dimensions }
            maximum = max(maximum, Int(measured.width * measured.height))
        }
        return maximum
    }
}
