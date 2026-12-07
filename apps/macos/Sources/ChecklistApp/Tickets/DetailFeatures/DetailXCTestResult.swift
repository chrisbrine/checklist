import Foundation

enum DetailXCTestResult {
    static func parse(_ text: String) throws -> DetailTestResult {
        let patterns = try Patterns()
        let deadline = ContinuousClock.now + .milliseconds(250)
        var run = Run()
        for line in text.split(whereSeparator: \.isNewline) {
            try Task.checkCancellation()
            guard line.utf8.count <= 65_536, ContinuousClock.now < deadline else { throw DetailTestResultError.limit }
            try run.append(line.trimmingCharacters(in: .whitespaces), patterns: patterns)
        }
        return try run.summary()
    }

    private struct Patterns {
        let suite: NSRegularExpression
        let test: NSRegularExpression
        let total: NSRegularExpression

        init() throws {
            suite = try NSRegularExpression(pattern: "^Test Suite '(.{1,512})' (started|passed|failed)[ .]")
            test = try NSRegularExpression(pattern: "^Test Case '(.{1,512})' (passed|failed|skipped) ")
            total = try NSRegularExpression(pattern: "^Executed ([0-9]+) tests?, with (?:([0-9]+) tests? skipped and )?([0-9]+) failures?")
        }
    }

    private struct Run {
        private var suites: [String] = []
        private var cases: [DetailTestCase] = []
        private var started = false
        private var closed = false
        private var declared: [String: Int]?
        private var rootOutcome: String?

        mutating func append(_ line: String, patterns: Patterns) throws {
            if let match = Self.match(patterns.suite, line), match.count == 2 {
                try suite(match[0], state: match[1])
            } else if line.hasPrefix("Test Suite ") {
                throw DetailTestResultError.incomplete
            }
            if let match = Self.match(patterns.test, line), match.count == 2 {
                guard !suites.isEmpty, cases.count < DetailTestResultParser.maxCases else { throw DetailTestResultError.incomplete }
                cases.append(try .init(name: match[0], outcome: match[1]))
            }
            if closed, let counts = Self.match(patterns.total, line) { try finish(counts) }
        }

        private mutating func finish(_ counts: [String]) throws {
            guard declared == nil, counts.count == 3, let total = Int(counts[0]), let failed = Int(counts[2])
            else { throw DetailTestResultError.incomplete }
            let skipped = Int(counts[1]) ?? 0
            declared = ["total": total, "failed": failed, "skipped": skipped]
        }

        private mutating func suite(_ name: String, state: String) throws {
            if state == "started" {
                guard !closed, suites.count < 64 else { throw DetailTestResultError.incomplete }
                if suites.isEmpty {
                    guard !started, ["All tests", "Selected tests"].contains(name) else { throw DetailTestResultError.incomplete }
                    started = true
                }
                suites.append(name)
            } else {
                guard suites.last == name else { throw DetailTestResultError.incomplete }
                suites.removeLast()
                if suites.isEmpty {
                    closed = true
                    rootOutcome = state
                }
            }
        }

        func summary() throws -> DetailTestResult {
            guard started, closed, let declared, cases.count == declared["total"] else { throw DetailTestResultError.incomplete }
            return .init(format: .xctest, cases: cases, declared: declared, outcome: rootOutcome)
        }

        private static func match(_ regex: NSRegularExpression, _ text: String) -> [String]? {
            guard let match = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) else { return nil }
            return (1..<match.numberOfRanges).map { index in
                Range(match.range(at: index), in: text).map { String(text[$0]) } ?? ""
            }
        }
    }
}
