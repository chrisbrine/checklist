import Foundation
#if canImport(FoundationXML)
import FoundationXML
#endif

struct DetailTestResult: Equatable, Sendable {
    enum Format: String, Sendable { case nunit = "NUnit XML", trx = "TRX", xctest = "Swift XCTest output" }
    let format: Format
    let total: Int
    let passed: Int
    let failed: Int
    let skipped: Int
    let other: Int
    let failingNames: [String]
    let warnings: [String]

    init(format: Format, cases: [DetailTestCase], declared: [String: Int] = [:], outcome: String? = nil) {
        self.format = format
        total = cases.count
        passed = cases.count { Self.success.contains($0.outcome) }
        failingNames = cases.filter { Self.failure.contains($0.outcome) }.map(\.name)
        failed = failingNames.count
        skipped = cases.count { Self.skip.contains($0.outcome) }
        other = total - passed - failed - skipped
        let observed = ["total": total, "passed": passed, "failed": failed, "skipped": skipped, "notExecuted": skipped]
        var warnings = declared.keys.sorted().compactMap { key in
            declared[key] == observed[key] ? nil : "Declared \(key) differs from the parsed cases."
        }
        if other > 0 { warnings.append("Other outcomes include pending, inconclusive or unrecognized results.") }
        if let outcome, !Self.success.contains(outcome.lowercased()), failed + other == 0 {
            warnings.append("The report gives an overall outcome of \(outcome.prefix(80)).")
        }
        self.warnings = warnings
    }

    private static let success = ["passed", "success", "completed"]
    private static let failure = ["failed", "failure", "error", "timeout", "aborted"]
    private static let skip = ["skipped", "ignored", "notexecuted", "notrun"]
}

struct DetailTestCase: Equatable {
    let name: String
    let outcome: String

    init(name: String, outcome: String) throws {
        guard !name.isEmpty, name.count <= 512, outcome.utf8.count <= 128 else { throw DetailTestResultError.limit }
        self.name = name
        self.outcome = outcome.lowercased()
    }
}

enum DetailTestResultError: LocalizedError {
    case unsupported, incomplete, limit

    var errorDescription: String? {
        switch self {
        case .unsupported: "Use a complete UTF-8 NUnit XML, TRX or Swift XCTest result."
        case .incomplete: "The report is incomplete or its structure is unsupported."
        case .limit: "The report exceeds the parsing limits."
        }
    }
}

enum DetailTestResultParser {
    static let maxBytes = 4 * 1024 * 1024
    static let maxCases = 20_000

    static func parse(_ data: Data) throws -> DetailTestResult {
        guard data.count <= maxBytes else { throw DetailTestResultError.limit }
        guard let input = String(data: data, encoding: .utf8) else { throw DetailTestResultError.unsupported }
        let text = input.trimmingCharacters(in: .whitespacesAndNewlines.union(CharacterSet(charactersIn: "\u{FEFF}")))
        try Task.checkCancellation()
        if text.hasPrefix("<") { return try parseXML(text) }
        return try DetailXCTestResult.parse(text)
    }

    private static func parseXML(_ text: String) throws -> DetailTestResult {
        guard text.range(of: "<!DOCTYPE", options: .caseInsensitive) == nil,
              text.range(of: "<!ENTITY", options: .caseInsensitive) == nil else { throw DetailTestResultError.unsupported }
        let document = try XMLDocument(data: Data(text.utf8), options: [.nodeLoadExternalEntitiesNever])
        guard let root = document.rootElement() else { throw DetailTestResultError.incomplete }
        switch root.localName {
        case "test-run", "test-results":
            return try xmlResult(.nunit, root: root, cases: root, counters: root, outcome: root.attribute(forName: "result")?.stringValue)
        case "TestRun":
            let results = child("Results", under: root)
            let summary = child("ResultSummary", under: root)
            return try xmlResult(.trx, root: root, cases: results, counters: child("Counters", under: summary),
                                 outcome: summary?.attribute(forName: "outcome")?.stringValue)
        default: throw DetailTestResultError.unsupported
        }
    }

    private static func xmlResult(_ format: DetailTestResult.Format, root: XMLElement, cases: XMLElement?,
                                  counters: XMLElement?, outcome: String?) throws -> DetailTestResult {
        let values = try collect(cases ?? root, format: format)
        let totals = try declared(counters)
        guard !values.isEmpty || totals["total"] == 0 else { throw DetailTestResultError.incomplete }
        return DetailTestResult(format: format, cases: values, declared: totals, outcome: outcome)
    }

    private static func child(_ name: String, under node: XMLElement?) -> XMLElement? {
        node?.children?.compactMap { $0 as? XMLElement }.first { $0.localName == name }
    }

    private static func collect(_ root: XMLElement, format: DetailTestResult.Format) throws -> [DetailTestCase] {
        let limit = ContinuousClock.now + .milliseconds(250)
        var stack = [(root, 0)]
        var results: [DetailTestCase] = []
        while let (node, depth) = stack.popLast() {
            try Task.checkCancellation()
            guard depth <= 64, stack.count <= 100_000, results.count <= maxCases, ContinuousClock.now < limit
            else { throw DetailTestResultError.limit }
            let children = (node.children ?? []).compactMap { $0 as? XMLElement }
            if let result = try xmlCase(node, children: children, format: format) { results.append(result) }
            stack.append(contentsOf: children.reversed().map { ($0, depth + 1) })
        }
        guard results.count <= maxCases else { throw DetailTestResultError.limit }
        return results
    }

    private static func xmlCase(_ node: XMLElement, children: [XMLElement], format: DetailTestResult.Format) throws -> DetailTestCase? {
        if format == .nunit, node.localName == "test-case" {
            return try .init(name: node.attribute(forName: "fullname")?.stringValue ??
                             node.attribute(forName: "name")?.stringValue ?? "Unnamed test",
                             outcome: node.attribute(forName: "result")?.stringValue ?? "unknown")
        }
        if format == .trx, node.localName == "UnitTestResult",
           !children.contains(where: { ["UnitTestResult", "InnerResults"].contains($0.localName ?? "") }) {
            return try .init(name: node.attribute(forName: "testName")?.stringValue ?? "Unnamed test",
                             outcome: node.attribute(forName: "outcome")?.stringValue ?? "unknown")
        }
        return nil
    }

    private static func declared(_ counters: XMLElement?) throws -> [String: Int] {
        var counts: [String: Int] = [:]
        for name in ["total", "passed", "failed", "skipped", "notExecuted"] {
            guard let entry = counters?.attribute(forName: name)?.stringValue else { continue }
            guard let count = Int(entry), (0...1_000_000).contains(count) else { throw DetailTestResultError.incomplete }
            counts[name] = count
        }
        return counts
    }
}
