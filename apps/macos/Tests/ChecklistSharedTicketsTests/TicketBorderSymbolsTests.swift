import ChecklistTicketIntents
import Foundation
import XCTest

private struct SymbolGraphFile: Decodable {
    let symbols: [SymbolGraphNode]
}

private struct SymbolGraphKind: Decodable {
    let identifier: String
}

private struct SymbolGraphFragment: Decodable {
    let kind: String
    let spelling: String
}

private struct SymbolGraphNode: Decodable {
    let kind: SymbolGraphKind
    let pathComponents: [String]
    let accessLevel: String
    let declarationFragments: [SymbolGraphFragment]?
}

/// Border Check 2: extracts the compiler symbol graph of `ChecklistTicketIntents` and checks every
/// `package`/`public` symbol against the reviewed allowlist, forbidding closures, clients, views, and `Any`.
enum TicketSymbolGraphAudit {
    private static let synthesizedLeaves: Set<String> = [
        "==(_:_:)", "!=(_:_:)", "hash(into:)", "hashValue", "allCases",
        "RawValue", "init(rawValue:)", "CodingKeys", "init(from:)", "encode(to:)",
    ]

    private static let forbiddenTypeWords: Set<String> = [
        "Any", "AnyView", "View", "ChecklistClient", "OwnerAction", "OwnerCommandJournal",
        "WKWebView", "URLSession", "NSPasteboard", "NSWorkspace", "NSView", "NSWindow",
    ]

    static func parseAllowlist(_ text: String) -> Set<String> {
        Set(text.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("#") })
    }

    static func verify(graphData: Data, allowlist: Set<String>) throws -> [String] {
        let graph = try JSONDecoder().decode(SymbolGraphFile.self, from: graphData)
        var violations: [String] = []
        var exported = Set<String>()
        for symbol in graph.symbols where symbol.accessLevel == "package" || symbol.accessLevel == "public" {
            guard let leaf = symbol.pathComponents.last, !synthesizedLeaves.contains(leaf) else { continue }
            let qualified = symbol.pathComponents.joined(separator: ".")
            exported.insert(qualified)
            violations.append(contentsOf: checkSymbolSafety(symbol, name: qualified))
        }
        let added = exported.subtracting(allowlist).sorted()
        let missing = allowlist.subtracting(exported).sorted()
        if !added.isEmpty { violations.append("Unlisted exported symbols: \(added.joined(separator: ", "))") }
        if !missing.isEmpty { violations.append("Missing allowlisted symbols: \(missing.joined(separator: ", "))") }
        return violations
    }

    private static func checkSymbolSafety(_ symbol: SymbolGraphNode, name: String) -> [String] {
        var issues: [String] = []
        let fragments = symbol.declarationFragments ?? []
        let declaration = fragments.map(\.spelling).joined()
        if symbol.kind.identifier == "swift.func" {
            issues.append("\(name): free function is forbidden in ChecklistTicketIntents")
        }
        if hasClosure(declaration, kind: symbol.kind.identifier) {
            issues.append("\(name): closure type is forbidden in ChecklistTicketIntents")
        }
        let words = Set(declaration.matches(of: /[A-Za-z_][A-Za-z0-9_]*/).map { String($0.output) })
        let bad = words.intersection(forbiddenTypeWords).sorted()
        if !bad.isEmpty {
            issues.append("\(name): forbidden type reference \(bad.joined(separator: ", "))")
        }
        if symbol.kind.identifier != "swift.protocol" && words.contains("AnyObject") {
            issues.append("\(name): AnyObject is forbidden outside protocol class constraints")
        }
        return issues
    }

    private static func hasClosure(_ declaration: String, kind: String) -> Bool {
        if declaration.contains("@escaping") { return true }
        if kind == "swift.property" || kind == "swift.enum.case" {
            return declaration.contains("->")
        }
        guard let open = declaration.firstIndex(of: "("),
              let close = matchingParen(in: declaration, from: open) else { return false }
        return declaration[open...close].contains("->")
    }

    private static func matchingParen(in text: String, from open: String.Index) -> String.Index? {
        var depth = 0
        var index = open
        while index < text.endIndex {
            if text[index] == "(" { depth += 1 }
            if text[index] == ")" {
                depth -= 1
                if depth == 0 { return index }
            }
            index = text.index(after: index)
        }
        return nil
    }
}

final class TicketBorderSymbolsTests: XCTestCase {
    private var fixturePath: URL {
        URL(filePath: #filePath).deletingLastPathComponent().appending(path: "Fixtures/ticket-intents-symbols.txt")
    }

    func testExportedSymbolGraphMatchesReviewedAllowlistAndHasNoClosuresClientsViewsOrAny() throws {
        let allowlist = TicketSymbolGraphAudit.parseAllowlist(try String(contentsOf: fixturePath, encoding: .utf8))
        XCTAssertFalse(allowlist.isEmpty)
        let graphData = try extractCompilerSymbolGraph(module: "ChecklistTicketIntents")
        let violations = try TicketSymbolGraphAudit.verify(graphData: graphData, allowlist: allowlist)
        XCTAssertEqual(violations, [])
    }

    /// Planted faults for Border Check 2: adding `sign()`, a closure, `Any`, `AnyView`, or `ChecklistClient` must fail.
    func testPlantedFaultsFailSymbolGraphBorderCheck() throws {
        let baseAllowlist: Set<String> = ["TicketID", "TicketID.rawValue"]
        let cleanGraph = makeGraph([
            symbol(kind: "swift.struct", path: ["TicketID"], decl: "package struct TicketID"),
            symbol(kind: "swift.property", path: ["TicketID", "rawValue"], decl: "package let rawValue: String"),
        ])
        XCTAssertEqual(try TicketSymbolGraphAudit.verify(graphData: cleanGraph, allowlist: baseAllowlist), [])

        let plantedSign = makeGraph([
            symbol(kind: "swift.struct", path: ["TicketID"], decl: "package struct TicketID"),
            symbol(kind: "swift.property", path: ["TicketID", "rawValue"], decl: "package let rawValue: String"),
            symbol(kind: "swift.func", path: ["sign()"], decl: "package func sign()"),
        ])
        XCTAssertFalse(try TicketSymbolGraphAudit.verify(graphData: plantedSign, allowlist: baseAllowlist).isEmpty)

        let plantedClosure = makeGraph([
            symbol(kind: "swift.struct", path: ["TicketID"], decl: "package struct TicketID"),
            symbol(kind: "swift.property", path: ["TicketID", "rawValue"], decl: "package let rawValue: () -> Void"),
        ])
        XCTAssertFalse(try TicketSymbolGraphAudit.verify(graphData: plantedClosure, allowlist: baseAllowlist).isEmpty)

        let plantedAny = makeGraph([
            symbol(kind: "swift.struct", path: ["TicketID"], decl: "package struct TicketID"),
            symbol(kind: "swift.property", path: ["TicketID", "rawValue"], decl: "package let rawValue: Any"),
        ])
        XCTAssertFalse(try TicketSymbolGraphAudit.verify(graphData: plantedAny, allowlist: baseAllowlist).isEmpty)

        let plantedClient = makeGraph([
            symbol(kind: "swift.struct", path: ["TicketID"], decl: "package struct TicketID"),
            symbol(kind: "swift.property", path: ["TicketID", "rawValue"], decl: "package let rawValue: ChecklistClient"),
        ])
        XCTAssertFalse(try TicketSymbolGraphAudit.verify(graphData: plantedClient, allowlist: baseAllowlist).isEmpty)

        let plantedView = makeGraph([
            symbol(kind: "swift.struct", path: ["TicketID"], decl: "package struct TicketID"),
            symbol(kind: "swift.property", path: ["TicketID", "rawValue"], decl: "package let rawValue: AnyView"),
        ])
        XCTAssertFalse(try TicketSymbolGraphAudit.verify(graphData: plantedView, allowlist: baseAllowlist).isEmpty)
    }

    private func extractCompilerSymbolGraph(module: String) throws -> Data {
        let binDir = Bundle(for: Self.self).bundleURL.deletingLastPathComponent()
        let sdk = try runProcess("/usr/bin/xcrun", ["--show-sdk-path"]).trimmingCharacters(in: .whitespacesAndNewlines)
        let tmp = FileManager.default.temporaryDirectory.appending(path: "symbol-graph-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }
        #if arch(arm64)
        let triple = "arm64-apple-macosx14.0"
        #else
        let triple = "x86_64-apple-macosx14.0"
        #endif
        var args = [
            "swift-symbolgraph-extract",
            "-module-name", module,
            "-target", triple,
            "-sdk", sdk,
            "-I", binDir.path(percentEncoded: false),
            "-minimum-access-level", "internal",
            "-output-dir", tmp.path(percentEncoded: false),
        ]
        let modulesDir = binDir.appending(path: "Modules")
        if FileManager.default.fileExists(atPath: modulesDir.path(percentEncoded: false)) {
            args += ["-I", modulesDir.path(percentEncoded: false)]
        }
        _ = try runProcess("/usr/bin/xcrun", args)
        return try Data(contentsOf: tmp.appending(path: "\(module).symbols.json"))
    }

    private func runProcess(_ executable: String, _ arguments: [String]) throws -> String {
        let process = Process()
        process.executableURL = URL(filePath: executable)
        process.arguments = arguments
        let stdout = Pipe(), stderr = Pipe()
        process.standardOutput = stdout
        process.standardError = stderr
        try process.run()
        process.waitUntilExit()
        let out = String(decoding: stdout.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        let err = String(decoding: stderr.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        guard process.terminationStatus == 0 else {
            throw NSError(domain: "TicketBorderSymbolsTests", code: Int(process.terminationStatus),
                          userInfo: [NSLocalizedDescriptionKey: "\(executable) failed: \(err)"])
        }
        return out
    }

    private func symbol(kind: String, path: [String], decl: String) -> [String: Any] {
        [
            "kind": ["identifier": kind],
            "pathComponents": path,
            "accessLevel": "package",
            "declarationFragments": [["kind": "text", "spelling": decl]],
        ]
    }

    private func makeGraph(_ symbols: [[String: Any]]) -> Data {
        (try? JSONSerialization.data(withJSONObject: ["symbols": symbols])) ?? Data()
    }
}
