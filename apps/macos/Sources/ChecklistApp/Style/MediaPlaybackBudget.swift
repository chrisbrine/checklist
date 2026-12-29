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

        func permitted(_ budget: Limit) -> Bool { refusal(budget) == nil }

        func refusal(_ budget: Limit) -> Refusal? {
            guard width.isFinite, height.isFinite, frames.isFinite, width > 0, height > 0, frames > 0 else { return .decoding }
            let size = "This clip is \(Int(width).formatted()) × \(Int(height).formatted()) pixels.", most = min(budget.pixels, 3840 * 2160)
            if max(width, height) > Double(budget.edge) { return .limit("\(size) A side can have at most \(budget.edge.formatted()) here.") }
            if width * height > Double(most) { return .limit("\(size) It can have at most \(most.formatted()) here.") }
            if frames > 36_000 { return .limit("This clip has \(Int(frames).formatted()) frames. It can have at most \(36_000.formatted()) here.") }
            return nil
        }
    }

    enum Refusal: LocalizedError {
        case localFile, decoding, empty, capacity, timeout
        /// The original is over a limit. The text names it.
        case limit(String)

        /// A verified file has the same bytes each time, so only an unavailable copy or a slow decoder can do better.
        var canRetry: Bool {
            switch self {
            case .localFile, .timeout: true
            case .decoding, .empty, .capacity, .limit: false
            }
        }

        static func size(_ bytes: Int, over limit: Int) -> Self {
            .limit("This file has \(bytes.formatted(.byteCount(style: .memory))). It can have at most \(limit.formatted(.byteCount(style: .memory))) here.")
        }

        var errorDescription: String? {
            switch self {
            case .localFile: "The verified original is unavailable for local playback."
            case .decoding: "macOS cannot play this format."
            case .empty: "This file is empty."
            case .limit(let text): text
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

    package static func restrictedAsset(url: URL) -> AVURLAsset {
        AVURLAsset(url: url, options: [
            AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue,
        ])
    }

    static func prepare(_ url: URL, limit: Limit) async throws -> Take {
        guard let kind = kind(url) else { throw Refusal.localFile }
        let values = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
        guard values.isRegularFile == true, let size = values.fileSize else { throw Refusal.localFile }
        guard size > 0 else { throw Refusal.empty }
        guard size <= limit.bytesPerTake else { throw Refusal.size(size, over: limit.bytesPerTake) }
        let asset = restrictedAsset(url: url)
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
        let longest = kind == .video ? 600 : 1_800
        guard time.seconds <= Double(longest) else {
            throw Refusal.limit("This original runs \(Int(time.seconds).formatted()) seconds. It can run at most \(longest.formatted()) here.")
        }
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
            if let refusal = measured.refusal(limit) { throw refusal }
            maximum = max(maximum, Int(measured.width * measured.height))
        }
        return maximum
    }
}
