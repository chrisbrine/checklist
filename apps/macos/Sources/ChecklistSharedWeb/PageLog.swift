import os

/// What the app keeps from a page, for its own log. Each text stands there once in a run and never holds a value.
enum PageLog {
    private static let limit = 64
    private static let log = Logger(subsystem: "org.checklist.app", category: "SharedPage")
    private static let noted = OSAllocatedUnfairLock(initialState: Set<String>())

    /// A field that the page neither lists nor leaves out on purpose. Add it to one of the two and to page-names.json.
    static func leftOut(_ name: String) { note("Left out a field that the page does not list: " + field(name)) }

    /// The page asked for something that its surface or its cursor does not allow now.
    static func refused(_ read: NativeProjection.Route) { note("Refused a read of the page: " + read.shape) }

    /// The answer does not fit the read, or a change made the read old. The page shows that in its own part.
    static func unusable(_ read: NativeProjection.Route) { note("Could not use the answer to a read of the page: " + read.shape) }

    private static func note(_ text: String) {
        if isFirst(text, in: noted) { log.notice("\(text, privacy: .public)") }
    }

    /// A key that does not look like a field name may be data, such as a digest. It stays out of the log.
    static func field(_ name: String) -> String {
        let isName = name.wholeMatch(of: /[a-z][a-z0-9_]{0,39}/) != nil && name.count(where: \.isNumber) <= 4
        return isName ? name : "(not a field name)"
    }

    static func isFirst(_ text: String, in noted: OSAllocatedUnfairLock<Set<String>>) -> Bool {
        noted.withLock { $0.count < limit && $0.insert(text).inserted }
    }
}

/// The contract of the waiting list names no ticket, and the server sends its key all the same. The page takes the ticket from the
/// round and the item, so it has no use for a second one. The others stand on requests only, which share the record of the server.
extension MediaSurface {
    nonisolated static let unused: Set<String> = ["task_key", "purpose", "requester", "withheld"]
    var unusedFields: Set<String> { Self.unused }
}
