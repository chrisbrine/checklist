import AVFoundation
import CoreImage
import Foundation
import os

/// Decodes bounded upright straight-RGBA8 frames from a local movie file using a single static `CIContext`
/// and a reused active `AVAssetReader` across sequential frame requests.
package enum MovieFrameDecoder {
    package static let edge = 2048
    package static let maxTime = 600_000_000
    private static let context = CIContext(options: [.outputPremultiplied: true, .cacheIntermediates: false])
    private static let srgb = CGColorSpace(name: CGColorSpace.sRGB)!

    package enum Issue: Error, Sendable { case unsupported, missing }

    package struct Frame: Sendable {
        package let width: Int
        package let height: Int
        package let stride: Int
        package let timeUs: Int
        package let durationUs: Int
        package let bytes: Data

        package var wire: [String: any Sendable] {
            ["width": width, "height": height, "stride": stride, "format": "sRGB-straight-RGBA8",
             "timeUs": timeUs, "durationUs": durationUs, "bytes": bytes.base64EncodedString()]
        }
    }

    package enum Decoded: Sendable {
        case end
        case frame(Frame)

        package var wire: [String: any Sendable] {
            switch self {
            case .end: ["end": true]
            case .frame(let rendered): rendered.wire
            }
        }
    }

    private struct ReaderHandle: @unchecked Sendable { let value: AVAssetReader }

    package actor Session {
        private let url: URL
        private var asset: AVURLAsset?
        private var track: AVAssetTrack?
        private var transform: CGAffineTransform = .identity
        private var fallbackDuration: CMTime = .invalid
        private var reader: AVAssetReader?
        private var output: AVAssetReaderTrackOutput?
        private var lastEndUs: Int?
        private let readerRef = OSAllocatedUnfairLock<ReaderHandle?>(initialState: nil)

        package init(url: URL) { self.url = url }

        package nonisolated func cancel() {
            readerRef.withLock { current in
                current?.value.cancelReading()
                current = nil
            }
        }

        package func decode(at time: Int) async throws -> Decoded {
            try Task.checkCancellation()
            let (asset, track) = try await loadTrack()
            if let existing = reader, existing.status == .reading, let output,
               let expected = lastEndUs, time >= expected - 1_000, time <= expected + 250_000 {
                return try nextSample(reader: existing, output: output, targetUs: time)
            }
            return try startAndRead(asset: asset, track: track, at: time)
        }

        private func loadTrack() async throws -> (AVURLAsset, AVAssetTrack) {
            if let asset, let track { return (asset, track) }
            let asset = AVURLAsset(url: url, options: [AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue])
            guard let track = try await asset.loadTracks(withMediaType: .video).first else { throw Issue.unsupported }
            let (size, transform, duration) = try await track.load(.naturalSize, .preferredTransform, .minFrameDuration)
            guard (1...CGFloat(MovieFrameDecoder.edge)).contains(size.width),
                  (1...CGFloat(MovieFrameDecoder.edge)).contains(size.height) else { throw Issue.unsupported }
            (self.asset, self.track, self.transform, self.fallbackDuration) = (asset, track, transform, duration)
            return (asset, track)
        }

        private func startAndRead(asset: AVURLAsset, track: AVAssetTrack, at time: Int) throws -> Decoded {
            resetReader()
            let reader = try AVAssetReader(asset: asset)
            let output = AVAssetReaderTrackOutput(track: track, outputSettings: [
                kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
            ])
            output.alwaysCopiesSampleData = false
            guard reader.canAdd(output) else { throw Issue.unsupported }
            reader.add(output)
            let start = CMTime(value: Int64(time), timescale: 1_000_000)
            reader.timeRange = CMTimeRange(start: start, duration: CMTime(seconds: 600, preferredTimescale: 600))
            guard reader.startReading() else { throw Issue.unsupported }
            (self.reader, self.output) = (reader, output)
            let handle = ReaderHandle(value: reader)
            readerRef.withLock { $0 = handle }
            return try nextSample(reader: reader, output: output, targetUs: time)
        }

        private func nextSample(reader: AVAssetReader, output: AVAssetReaderTrackOutput, targetUs: Int) throws -> Decoded {
            while let sample = output.copyNextSampleBuffer() {
                try Task.checkCancellation()
                let pts = sample.presentationTimeStamp
                let ptsUs = try MovieFrameDecoder.timestampUs(pts)
                if ptsUs + 1_000 < targetUs { continue }
                guard let image = sample.imageBuffer else { continue }
                let duration = sample.duration.isValid && sample.duration.isNumeric && sample.duration.seconds > 0
                    ? sample.duration : fallbackDuration
                let frame = try MovieFrameDecoder.render(CIImage(cvPixelBuffer: image).transformed(by: transform),
                                                         time: pts, duration: duration)
                lastEndUs = frame.timeUs + frame.durationUs
                return .frame(frame)
            }
            let status = reader.status
            resetReader()
            if status == .completed { return .end }
            throw Issue.missing
        }

        private func resetReader() {
            reader?.cancelReading()
            (reader, output, lastEndUs) = (nil, nil, nil)
            readerRef.withLock { $0 = nil }
        }
    }

    package static func timestampUs(_ time: CMTime) throws -> Int {
        guard time.isValid, time.isNumeric, !time.isIndefinite else { throw Issue.unsupported }
        let seconds = time.seconds
        guard seconds.isFinite, (0...600).contains(seconds) else { throw Issue.unsupported }
        return Int(seconds * 1_000_000)
    }

    package static func durationUs(_ duration: CMTime) throws -> Int {
        guard duration.isValid, duration.isNumeric, !duration.isIndefinite else { throw Issue.unsupported }
        let seconds = duration.seconds
        guard seconds.isFinite, seconds > 0, seconds <= 1 else { throw Issue.unsupported }
        return Int(seconds * 1_000_000)
    }

    package static func render(_ image: CIImage, time: CMTime, duration: CMTime) throws -> Frame {
        let bounds = image.extent.integral
        let ptsUs = try timestampUs(time), durUs = try durationUs(duration)
        guard (1...CGFloat(edge)).contains(bounds.width), (1...CGFloat(edge)).contains(bounds.height) else { throw Issue.unsupported }
        let width = Int(bounds.width), height = Int(bounds.height), stride = width * 4
        var bytes = Data(count: stride * height)
        let upright = image.transformed(by: CGAffineTransform(scaleX: 1, y: -1))
        bytes.withUnsafeMutableBytes { buffer in
            context.render(upright, toBitmap: buffer.baseAddress!, rowBytes: stride, bounds: upright.extent.integral,
                           format: .RGBA8, colorSpace: srgb)
            straighten(buffer.bindMemory(to: UInt8.self))
        }
        try Task.checkCancellation()
        return Frame(width: width, height: height, stride: stride, timeUs: ptsUs, durationUs: durUs, bytes: bytes)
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
