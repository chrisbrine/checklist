import AVFoundation
import ChecklistStyle
import ChecklistTransport
import CoreImage
import Foundation

/// One bounded sample per request. Delegates decoding to `MovieFrameDecoder` (static `CIContext` + reused `AVAssetReader`).
enum DesktopFrame {
    static let edge = MovieFrameDecoder.edge
    static let maxTime = MovieFrameDecoder.maxTime
    typealias Session = MovieFrameDecoder.Session
    typealias Decoded = MovieFrameDecoder.Decoded

    static func decodeRaw(_ source: VerifiedAsset, at time: Int) async throws -> Decoded {
        guard let file = source.file, (0...maxTime).contains(time),
              ["mov", "mp4", "m4v"].contains(file.url.pathExtension.lowercased()) else { throw WatchIssue.unsupported }
        return try await mapIssue { try await (source.frames ?? Session(url: file.url)).decode(at: time) }
    }

    static func decode(_ source: VerifiedAsset, at time: Int) async throws -> Wire {
        try await decodeRaw(source, at: time).wire
    }

    static func decodeMovie(_ url: URL, at time: Int) async throws -> Wire {
        let session = Session(url: url)
        defer { session.cancel() }
        return try await mapIssue { try await session.decode(at: time).wire }
    }

    static func render(_ image: CIImage, time: CMTime, duration: CMTime) throws -> Wire {
        do { return try MovieFrameDecoder.render(image, time: time, duration: duration).wire }
        catch MovieFrameDecoder.Issue.unsupported { throw WatchIssue.unsupported }
    }

    private static func mapIssue<T>(_ work: () async throws -> T) async throws -> T {
        do { return try await work() }
        catch MovieFrameDecoder.Issue.unsupported { throw WatchIssue.unsupported }
        catch MovieFrameDecoder.Issue.missing { throw WatchIssue.missing }
    }
}
