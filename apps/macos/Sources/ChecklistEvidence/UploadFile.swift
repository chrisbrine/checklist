import ChecklistTransport
import CryptoKit
import Foundation

package enum UploadFile {
    package static func hash(_ file: URL) async throws -> (Int64, String) {
        let values = try file.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey])
        guard values.isRegularFile == true, values.isSymbolicLink != true, let length = values.fileSize,
              (0...536_870_912).contains(length) else { throw ClientError.invalidRequest }
        let handle = try FileHandle(forReadingFrom: file)
        defer { try? handle.close() }
        var digest = SHA256()
        var size = 0
        while let chunk = try handle.read(upToCount: 256 * 1024), !chunk.isEmpty {
            try Task.checkCancellation()
            size += chunk.count
            guard size <= length else { throw WatchIssue.changed }
            digest.update(data: chunk)
        }
        guard size == length else { throw WatchIssue.changed }
        return (Int64(size), digest.finalize().map { String(format: "%02x", $0) }.joined())
    }
}
