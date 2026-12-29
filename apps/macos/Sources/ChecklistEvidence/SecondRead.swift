import ChecklistTransport

/// Reads a file, and once more when its permit had ended or the transfer was cut. Both happen to a good file: a permit lives for a
/// short time, and a read can wait behind two long downloads. Each try asks for a new permit, so the service decides on the access
/// again. A refusal ends it, and so does the second failure. The server signs a take only as a whole, so the second try begins from
/// zero. `second` runs before it: a view says so there.
package func readTwice<File: Sendable>(isolation: isolated (any Actor)? = #isolation, _ read: () async throws -> File,
                                       before second: () async throws -> Void = {}) async throws -> File {
    do { return try await read() }
    catch where WatchIssue(error) == .expired {
        try Task.checkCancellation()
        try await second()
        return try await read()
    }
}
