import AVFoundation
import ChecklistTransport
import CoreImage
import Foundation

/// One bounded sample per request. Never follow external movie references. Limit
/// decoded dimensions before opening a reader and use the source presentation clock.
enum DesktopFrame {
    static let edge = 2048
    static let maxTime = 600_000_000

    static func decode(_ source: VerifiedAsset, at time: Int) async throws -> Wire {
        guard let file = source.file, (0...maxTime).contains(time),
              ["mov", "mp4", "m4v"].contains(file.url.pathExtension.lowercased()) else { throw WatchIssue.unsupported }
        return try await decodeMovie(file.url, at: time)
    }

    static func decodeMovie(_ url: URL, at time: Int) async throws -> Wire {
        try Task.checkCancellation()
        let asset = AVURLAsset(url: url, options: [AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue])
        guard let track = try await asset.loadTracks(withMediaType: .video).first else { throw WatchIssue.unsupported }
        let (size, transform, duration) = try await track.load(.naturalSize, .preferredTransform, .minFrameDuration)
        guard (1...CGFloat(edge)).contains(size.width), (1...CGFloat(edge)).contains(size.height) else { throw WatchIssue.unsupported }
        return try sample(asset, track: track, at: time, transform: transform, duration: duration)
    }

    private static func sample(_ asset: AVAsset, track: AVAssetTrack, at time: Int,
                               transform: CGAffineTransform, duration: CMTime) throws -> Wire {
        try Task.checkCancellation()
        let reader = try AVAssetReader(asset: asset)
        let output = AVAssetReaderTrackOutput(track: track, outputSettings: [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA
        ])
        guard reader.canAdd(output) else { throw WatchIssue.unsupported }
        reader.add(output)
        reader.timeRange = CMTimeRange(start: CMTime(value: Int64(time), timescale: 1_000_000), duration: CMTime(seconds: 1, preferredTimescale: 600))
        guard reader.startReading() else { throw WatchIssue.unsupported }
        defer { reader.cancelReading() }
        guard let sample = output.copyNextSampleBuffer(), let image = sample.imageBuffer else {
            if reader.status == .completed { return ["end": true] }
            throw WatchIssue.missing
        }
        try Task.checkCancellation()
        let frame = CIImage(cvPixelBuffer: image).transformed(by: transform)
        return try render(frame, time: sample.presentationTimeStamp, duration: sample.duration.isNumeric ? sample.duration : duration)
    }

    static func render(_ image: CIImage, time: CMTime, duration: CMTime) throws -> Wire {
        let bounds = image.extent.integral
        guard (1...CGFloat(edge)).contains(bounds.width), (1...CGFloat(edge)).contains(bounds.height),
              (0...600).contains(time.seconds), duration.seconds > 0, duration.seconds <= 1,
              let srgb = CGColorSpace(name: CGColorSpace.sRGB) else { throw WatchIssue.unsupported }
        let width = Int(bounds.width), height = Int(bounds.height), stride = width * 4
        var bytes = Data(count: stride * height)
        let upright = image.transformed(by: CGAffineTransform(scaleX: 1, y: -1))
        let context = CIContext(options: [.outputPremultiplied: true])
        bytes.withUnsafeMutableBytes { buffer in
            context.render(upright, toBitmap: buffer.baseAddress!, rowBytes: stride, bounds: upright.extent.integral,
                           format: .RGBA8, colorSpace: srgb)
            straighten(buffer.bindMemory(to: UInt8.self))
        }
        try Task.checkCancellation()
        return ["width": width, "height": height, "stride": stride, "format": "sRGB-straight-RGBA8",
                "timeUs": Int(time.seconds * 1_000_000), "durationUs": Int(duration.seconds * 1_000_000),
                "bytes": bytes.base64EncodedString()]
    }

    private static func straighten(_ buffer: UnsafeMutableBufferPointer<UInt8>) {
        for pixel in stride(from: 0, to: buffer.count, by: 4) {
            let alpha = Int(buffer[pixel + 3])
            guard alpha < 255 else { continue }
            for channel in pixel...pixel + 2 {
                let value = Int(buffer[channel]) * 255 + alpha / 2
                buffer[channel] = alpha == 0 ? 0 : UInt8(clamping: value / alpha)
            }
        }
    }
}
