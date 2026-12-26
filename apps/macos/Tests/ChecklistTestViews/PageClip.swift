import AVFoundation
import ImageIO
import UniformTypeIdentifiers

/// A clip like the waiting ones: H.264, 512 x 512, 8 frames, 8 frames per second, 1.0 second, no sound.
/// Its background tells the clip, and a white bar in one of eight columns tells the frame.
package enum PageClip {
    package static let shades: [CGFloat] = [0.1, 0.3, 0.5, 0.7]
    /// How a video without colour information shows these shades.
    package static let drawnShades = [0.16, 0.41, 0.6, 0.76]

    package static func movie(_ clip: Int, size: (width: Int, height: Int) = (512, 512)) async throws -> Data {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("clip-\(UUID().uuidString).mp4")
        defer { try? FileManager.default.trashItem(at: url, resultingItemURL: nil) }
        let writer = try AVAssetWriter(outputURL: url, fileType: .mp4)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: size.width, AVVideoHeightKey: size.height,
        ])
        let frames = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA, kCVPixelBufferCGImageCompatibilityKey as String: true,
        ])
        writer.add(input)
        writer.startWriting()
        writer.startSession(atSourceTime: .zero)
        for number in 0..<8 {
            while !input.isReadyForMoreMediaData { try await Task.sleep(for: .milliseconds(2)) }
            var buffer: CVPixelBuffer?
            CVPixelBufferCreate(nil, size.width, size.height, kCVPixelFormatType_32BGRA, nil, &buffer)
            guard let buffer else { throw CocoaError(.fileWriteUnknown) }
            CVPixelBufferLockBaseAddress(buffer, [])
            draw(clip, number, size: size, into: CVPixelBufferGetBaseAddress(buffer), row: CVPixelBufferGetBytesPerRow(buffer))
            CVPixelBufferUnlockBaseAddress(buffer, [])
            frames.append(buffer, withPresentationTime: CMTime(value: CMTimeValue(number), timescale: 8))
        }
        input.markAsFinished()
        writer.endSession(atSourceTime: CMTime(value: 1, timescale: 1))
        await writer.finishWriting()
        return try Data(contentsOf: url)
    }

    /// A model sheet, much wider or much taller than a take.
    package static func sheet(width: Int, height: Int) throws -> Data {
        var pixels = Data(count: width * height * 4)
        let image = pixels.withUnsafeMutableBytes { draw(3, 0, size: (width, height), into: $0.baseAddress, row: width * 4)?.makeImage() }
        let data = NSMutableData()
        guard let image, let target = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil)
        else { throw CocoaError(.fileWriteUnknown) }
        CGImageDestinationAddImage(target, image, nil)
        CGImageDestinationFinalize(target)
        return data as Data
    }

    @discardableResult
    private static func draw(_ clip: Int, _ number: Int, size: (Int, Int), into base: UnsafeMutableRawPointer?, row: Int) -> CGContext? {
        let (width, height) = size
        let context = CGContext(data: base, width: width, height: height, bitsPerComponent: 8, bytesPerRow: row, space: CGColorSpaceCreateDeviceRGB(),
                                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        context?.setFillColor(gray: shades[clip % shades.count], alpha: 1)
        context?.fill(CGRect(x: 0, y: 0, width: width, height: height))
        context?.setFillColor(gray: 1, alpha: 1)
        context?.fill(CGRect(x: number * width / 8, y: height / 4, width: width / 8, height: height / 2))
        return context
    }
}
