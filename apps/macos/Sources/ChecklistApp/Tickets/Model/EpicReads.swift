import ChecklistOwner
import ChecklistTransport
import Foundation

struct EpicCatalogFilter: Equatable, Sendable {
    var text = ""
    var includesArchived = false

    var arguments: [URLQueryItem] {
        var args = [URLQueryItem(name: "projection", value: "summary"), .init(name: "limit", value: "40")]
        if !includesArchived { args.append(.init(name: "include_archived", value: "false")) }
        let search = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if !search.isEmpty { args.append(.init(name: "text", value: search)) }
        return args
    }
}

struct EpicCatalogPage: Sendable {
    var rows: [WatchRow] = []
    var next: String?
    var reset = false

    static func read(_ client: ChecklistClient, project: String, filter: EpicCatalogFilter?, cursor: String?,
                     generation: String?) async throws -> Self {
        do {
            return try await fetch(client, project: project, filter: filter, cursor: cursor, generation: generation)
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            var first = try await fetch(client, project: project, filter: filter, cursor: nil, generation: generation)
            first.reset = true
            return first
        }
    }

    private static func fetch(_ client: ChecklistClient, project: String, filter: EpicCatalogFilter?, cursor: String?,
                              generation: String?) async throws -> Self {
        var args = filter?.arguments ?? [URLQueryItem(name: "limit", value: "40")]
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        let value: WatchValue
        do {
            value = try await client.watchRead(["v1", "projects", project, "epics"], project: project,
                                               generation: generation, args)
        } catch let error as ClientError where filter != nil && error.isUnavailableProjection {
            return Self(reset: true)
        }
        let groups = try value.requireArray("groups")
        let rows = groups.compactMap { WatchRow($0, project: project) }
        let next = value.text("next_cursor")
        guard rows.count == groups.count, cursor == nil || next != cursor else { throw ClientError.invalidResponse }
        return Self(rows: rows, next: next)
    }
}

package func fetchEpics(_ client: ChecklistClient, project: String, cursor: String?, generation: String?) async throws
    -> (rows: [WatchRow], next: String?, reset: Bool)
{
    let page = try await EpicCatalogPage.read(client, project: project, filter: nil, cursor: cursor, generation: generation)
    return (page.rows, page.next, page.reset)
}
