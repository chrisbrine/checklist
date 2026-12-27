import Foundation
import XCTest

enum TicketBorderSources {
    static func swiftFiles(in folder: String, from filePath: String = #filePath) throws -> [(name: String, text: String)] {
        let root = URL(filePath: filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        let dir = root.appending(path: folder)
        guard let enumerator = FileManager.default.enumerator(
            at: dir,
            includingPropertiesForKeys: [.isRegularFileKey],
            options: [.skipsHiddenFiles]
        ) else {
            XCTFail("Could not enumerate \(folder)")
            return []
        }
        let basePath = dir.standardizedFileURL.path + "/"
        var urls: [URL] = []
        for case let url as URL in enumerator {
            let values = try url.resourceValues(forKeys: [.isRegularFileKey])
            if values.isRegularFile == true, url.pathExtension == "swift" {
                urls.append(url)
            }
        }
        urls.sort { $0.path < $1.path }
        XCTAssertFalse(urls.isEmpty, "Expected Swift files in \(folder)")
        return try urls.map { url in
            let rel = url.standardizedFileURL.path.replacingOccurrences(of: basePath, with: "")
            return (rel, try String(contentsOf: url, encoding: .utf8))
        }
    }
}
