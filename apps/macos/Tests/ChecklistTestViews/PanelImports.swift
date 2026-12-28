import Foundation
import XCTest

/// Native panels must remain independent of the web view and its bridge.
package func assertNativePanelImports(_ module: String, file: StaticString = #filePath, line: UInt = #line) throws {
    let root = URL(filePath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    let directory = root.appending(path: "Sources/\(module)")
    let files = try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
        .filter { $0.pathExtension == "swift" }
    XCTAssertFalse(files.isEmpty, module, file: file, line: line)
    let forbidden = ["import WebKit", "import ChecklistSharedWeb", "import ChecklistSharedTickets", "@testable", "@_exported"]
    for source in files {
        let text = try String(contentsOf: source, encoding: .utf8)
        for token in forbidden {
            XCTAssertFalse(text.contains(token), "\(source.lastPathComponent) must not contain \(token)", file: file, line: line)
        }
    }
}
