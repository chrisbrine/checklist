import XCTest

/// The border around the shared page, read from the sources. A page of another module gets a reader and values.
final class PageBorderTests: XCTestCase {
    /// Modules that hold a page. Each one may import only these.
    private let surfaces = ["Tests/ChecklistTestSurface", "Sources/ChecklistSharedNeedsYou"]
    private let allowed: Set<String> = ["ChecklistSharedWeb", "Foundation", "SwiftUI"]
    /// What `ChecklistSharedWeb` shows to other modules. A star marks what holds the client: only the app may use it.
    private let exported: Set<String> = [
        "PageSurface", "PageReader", "PageRefusal", "PageRequestRule", "PageRequest", "PageChange", "PageRegistry", "PageID", "PageProject",
        "PageValue", "PageAddress", "PageFile", "PageFileHandle", "PageRule", "PageRoute", "PagePreference", "PageCommands",
        "WebBundle", "*SharedPage", "*DesktopEvents", "*MediaPage", "*MediaTakeCommands",
    ]

    private var root: URL { URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent() }

    private func sources(_ folder: String) throws -> [(name: String, text: String)] {
        let files = try FileManager.default.contentsOfDirectory(at: root.appending(path: folder), includingPropertiesForKeys: nil)
        let swift = files.filter { $0.pathExtension == "swift" }.sorted { $0.path < $1.path }
        XCTAssertFalse(swift.isEmpty, folder)
        return try swift.map { ($0.lastPathComponent, try String(contentsOf: $0, encoding: .utf8)) }
    }

    private func words(_ text: String) -> Set<String> { Set(text.matches(of: /[A-Za-z_][A-Za-z0-9_]*/).map { String($0.output) }) }

    func testAPageImportsOnlyTheSharedWebModule() throws {
        for folder in surfaces {
            for (name, text) in try sources(folder) {
                let imports = text.matches(of: /(?m)^\s*(?:@[A-Za-z_]+(?:\([^)]*\))?\s+)*(?:(?:package|public|internal|private|fileprivate)\s+)?import\s+(?:(?:struct|class|enum|protocol|func|let|var|typealias)\s+)?([A-Za-z_]+)/)
                XCTAssertTrue(Set(imports.map { String($0.output.1) }).isSubset(of: allowed), "\(folder)/\(name)")
            }
        }
    }

    func testExportedNamesAreTheReviewedOnes() throws {
        var found = Set<String>()
        let pattern = /(?m)^(?:@[A-Za-z_]+(?:\([^)]*\))?\s+)*(?:package|public)\s+(?:final\s+|indirect\s+)*(?:class|struct|enum|protocol|actor|typealias|func|let|var)\s+([A-Za-z_]+)/
        for (name, text) in try sources("Sources/ChecklistSharedWeb") {
            found.formUnion(text.matches(of: pattern).map { String($0.output.1) })
            XCTAssertFalse(text.contains("@_exported"), name)
        }
        XCTAssertEqual(found, Set(exported.map { $0.replacingOccurrences(of: "*", with: "") }))
    }

    /// A type that can reach the client must carry the star, so nobody can add one unseen.
    func testEveryExportThatTakesTheClientIsMarked() throws {
        let marked = Set(exported.filter { $0.hasPrefix("*") }.map { String($0.dropFirst()) })
        for (name, text) in try sources("Sources/ChecklistSharedWeb") {
            for line in text.split(separator: "\n") where line.contains("package ") || line.contains("public ") {
                guard line.contains("ChecklistClient") else { continue }
                XCTAssertTrue(marked.contains { text.contains("package struct \($0)") || text.contains("package final class \($0)") }, "\(name): \(line)")
            }
        }
        for folder in surfaces {
            for (name, text) in try sources(folder) { XCTAssertTrue(words(text).isDisjoint(with: marked), "\(folder)/\(name)") }
        }
    }

    func testAPageHasNoClientAndNoCommand() throws {
        // FocusedValue can infer MediaTakeCommands without spelling the type.
        let forbidden: Set<String> = ["ChecklistClient", "OwnerAction", "OwnerCommandJournal", "mediaTake", "submit", "sign", "WKWebView", "URLSession",
                                      "NSPasteboard", "NSWorkspace"]
        for folder in surfaces {
            for (name, text) in try sources(folder) {
                XCTAssertTrue(words(text).isDisjoint(with: forbidden), "\(folder)/\(name)")
                for made in text.matches(of: /init\(_ [a-z]+: ([^,)]+)/) where name.hasSuffix("Surface.swift") {
                    XCTAssertEqual(String(made.output.1), "any PageReader", "\(folder)/\(name)")
                }
            }
        }
    }
}
