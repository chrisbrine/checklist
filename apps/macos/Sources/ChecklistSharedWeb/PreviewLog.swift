import ChecklistTransport
import Foundation
import os

/// Why the strip could not show its small preview, for the log of the app: `log show --predicate 'category == "StripPreview"'`.
/// Each kind stands there once in a run. It never holds a name, an address, an identity, or any words of an error.
@MainActor enum PreviewLog {
    enum Step: String { case reading, checking, playing }

    private static let limit = 64
    private static let log = Logger(subsystem: "org.checklist.app", category: "StripPreview")
    private(set) static var noted: Set<String> = []

    static func failed(_ step: Step, _ error: any Error) {
        let text = "\(step.rawValue): \(kind(of: error))"
        guard noted.count < limit, noted.insert(text).inserted else { return }
        log.notice("No small preview, \(text, privacy: .public)")
    }

    static func kind(of error: any Error) -> String {
        if case ClientError.refused(let status, let code) = error { return "refused \(status) \(word(code ?? "none"))" }
        if Mirror(reflecting: error).displayStyle == .enum { return "\(word("\(type(of: error))")).\(name(of: error))" }
        // The system counts its errors in domains, and often keeps the real reason one level below.
        let outer = error as NSError
        return ([outer] + outer.underlyingErrors.prefix(1).map { $0 as NSError }).map { "\(word($0.domain)) \($0.code)" }.joined(separator: ", ")
    }

    /// The name of the case alone. What it carries may be data.
    private static func name(of error: any Error) -> String {
        word(Mirror(reflecting: error).children.first?.label ?? "\(error)")
    }

    /// A text that does not look like a name in a program may be data.
    private static func word(_ text: String) -> String {
        text.wholeMatch(of: /[A-Za-z][A-Za-z_.]{0,63}/) == nil ? "(other)" : text
    }
}
