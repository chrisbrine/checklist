import os

/// A field of an answer that a page does not list. The page gets none of it. The log of the app gets the name, once in
/// a run, so that somebody can add the field or leave it out for good.
enum UnlistedField {
    private static let limit = 64
    private static let log = Logger(subsystem: "org.checklist.app", category: "SharedPage")
    private static let noted = OSAllocatedUnfairLock(initialState: Set<String>())

    static func note(_ name: String) {
        guard let new = first(name, in: noted) else { return }
        log.notice("Left out a field that the page does not list: \(new, privacy: .public)")
    }

    /// The text for the log when this is the first time. A key that does not look like a field name may be data, so it stays out.
    static func first(_ name: String, in noted: OSAllocatedUnfairLock<Set<String>>) -> String? {
        let known = name.wholeMatch(of: /[a-z][a-z0-9_]{0,63}/) != nil ? name : "(not a field name)"
        return noted.withLock { $0.count < limit && $0.insert(known).inserted ? known : nil }
    }
}
