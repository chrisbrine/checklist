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
    typealias Rendered = MovieFrameDecoder.Frame
    typealias Decoded = MovieFrameDecoder.Decoded

    static func decodeRaw(_ source: VerifiedAsset, at time: Int) async throws -> Decoded {
        guard let file = source.file, (0...maxTime).contains(time),
              ["mov", "mp4", "m4v"].contains(file.url.pathExtension.lowercased()) else { throw WatchIssue.unsupported }
        do {
            if let session = source.frames { return try await session.decode(at: time) }
            return try await Session(url: file.url).decode(at: time)
        } catch MovieFrameDecoder.Issue.unsupported { throw WatchIssue.unsupported }
        catch MovieFrameDecoder.Issue.missing { throw WatchIssue.missing }
    }

    static func decode(_ source: VerifiedAsset, at time: Int) async throws -> Wire {
        wire(try await decodeRaw(source, at: time))
    }

    static func decodeMovie(_ url: URL, at time: Int) async throws -> Wire {
        let session = Session(url: url)
        defer { session.cancel() }
        do { return wire(try await session.decode(at: time)) }
        catch MovieFrameDecoder.Issue.unsupported { throw WatchIssue.unsupported }
        catch MovieFrameDecoder.Issue.missing { throw WatchIssue.missing }
    }

    static func render(_ image: CIImage, time: CMTime, duration: CMTime) throws -> Wire {
        do { return wire(try MovieFrameDecoder.render(image, time: time, duration: duration)) }
        catch MovieFrameDecoder.Issue.unsupported { throw WatchIssue.unsupported }
    }

    private static func wire(_ decoded: Decoded) -> Wire {
        switch decoded {
        case .end: return ["end": true]
        case .frame(let rendered): return wire(rendered)
        }
    }

    private static func wire(_ rendered: Rendered) -> Wire {
        ["width": rendered.width, "height": rendered.height, "stride": rendered.stride,
         "format": "sRGB-straight-RGBA8", "timeUs": rendered.timeUs, "durationUs": rendered.durationUs,
         "bytes": rendered.bytes.base64EncodedString()]
    }
}
