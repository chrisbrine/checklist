import Foundation
import ImageIO
import UniformTypeIdentifiers

enum CapturePasteboardImage {
    static func png(_ data: Data) throws -> Data {
        let maximumBytes = 20 * 1024 * 1024
        let options = [kCGImageSourceShouldCache: false] as CFDictionary
        guard (1...maximumBytes).contains(data.count),
              let source = CGImageSourceCreateWithData(data as CFData, options),
              CGImageSourceGetCount(source) == 1,
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int, (1...16_384).contains(width),
              let height = properties[kCGImagePropertyPixelHeight] as? Int, (1...16_384).contains(height),
              width * height <= 16_777_216, let image = CGImageSourceCreateImageAtIndex(source, 0, options)
        else { throw CaptureInputError.invalidFile }
        let output = NSMutableData()
        guard let encoder = CGImageDestinationCreateWithData(output, UTType.png.identifier as CFString, 1, nil)
        else { throw CaptureInputError.invalidFile }
        CGImageDestinationAddImage(encoder, image, nil)
        guard CGImageDestinationFinalize(encoder), output.length <= maximumBytes else { throw CaptureInputError.invalidFile }
        return output as Data
    }
}
