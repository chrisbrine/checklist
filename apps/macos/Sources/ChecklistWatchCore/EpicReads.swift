import ChecklistTransport
import Foundation

package func fetchEpics(_ client: ChecklistClient, project: String, cursor: String?, generation: String?) async throws
    -> (rows: [WatchRow], next: String?, reset: Bool)
{
    do {
        let page = try await readEpicPage(client, project: project, cursor: cursor, generation: generation)
        return (page.rows, page.next, false)
    } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
        let page = try await readEpicPage(client, project: project, cursor: nil, generation: generation)
        return (page.rows, page.next, true)
    }
}

private func readEpicPage(_ client: ChecklistClient, project: String, cursor: String?,
                          generation: String?) async throws -> (rows: [WatchRow], next: String?) {
    var args = [URLQueryItem(name: "limit", value: "40")]
    if let cursor { args.append(.init(name: "cursor", value: cursor)) }
    let value = try await client.watchRead(["v1", "projects", project, "epics"], project: project,
                                           generation: generation, args)
    let groups = try value.requireArray("groups")
    let rows = groups.compactMap { WatchRow($0, project: project) }
    let next = value.text("next_cursor")
    guard rows.count == groups.count, cursor == nil || next != cursor else { throw ClientError.invalidResponse }
    return (rows, next)
}
