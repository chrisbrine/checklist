import Foundation
import XCTest

enum TicketBorderSources {
    static func swiftFiles(in folder: String, from filePath: String = #filePath) throws -> [(name: String, text: String)] {
        let root = URL(filePath: filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        let dir = root.appending(path: folder)
        let urls = try FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
            .sorted { $0.path < $1.path }
        XCTAssertFalse(urls.isEmpty, "Expected Swift files in \(folder)")
        return try urls.map { ($0.lastPathComponent, try String(contentsOf: $0, encoding: .utf8)) }
    }
}
