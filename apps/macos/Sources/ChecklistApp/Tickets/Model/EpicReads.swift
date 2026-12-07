import ChecklistOwner
import ChecklistTransport
import Foundation

package func fetchEpics(_ client: ChecklistClient, project: String, cursor: String?, generation: String?) async throws
    -> (rows: [WatchRow], next: String?, reset: Bool)
{
    func read(_ cursor: String?) async throws -> ([WatchRow], String?) {
        var args = [URLQueryItem(name: "limit", value: "40")]
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        let result = try await client.watchRead(["v1", "projects", project, "epics"], project: project,
                                               generation: generation, args)
        guard case .array = result["groups"] else { throw ClientError.invalidResponse }
        return (result["groups"].array.compactMap { WatchRow($0, project: project) }, result["next_cursor"].string)
    }
    do {
        let (rows, next) = try await read(cursor)
        return (rows, next, false)
    } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
        let (rows, next) = try await read(nil)
        return (rows, next, true)
    }
}
