import ChecklistTransport
import Foundation

enum WatchWindowReads {
    @TaskLocal static var windowID: UUID?
}

extension ChecklistClient {
    func readWatchProjection(_ query: ProjectionQuery) async throws -> Projection {
        try await read(query.forWorkspaceReader(WatchWindowReads.windowID))
    }
}

extension ProjectionQuery {
    package func forWorkspaceReader(_ windowID: UUID?) -> Self {
        guard let windowID else { return self }
        // The generation differentiates client-side read/cache entries only. Keep the
        // actual project selector and whether this query may reuse an ETag unchanged.
        let generation = windowID.uuidString + ":" + (scopeGeneration ?? "")
        return Self(path, arguments: arguments, projectID: projectID, scopeGeneration: generation,
                    reusable: reusable && (projectID == nil || scopeGeneration != nil))
    }
}
