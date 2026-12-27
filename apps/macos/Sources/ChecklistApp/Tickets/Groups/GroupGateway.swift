import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct GroupGateway: Sendable {
    package let client: ChecklistClient
    package let project: String

    package init(client: ChecklistClient, project: String) {
        self.client = client
        self.project = project
    }
    private let readerID = UUID()

    private var base: [String] { ["v1", "projects", project] }

    package func read(_ endpoint: String, arguments: [URLQueryItem] = []) async throws -> WatchValue {
        try await read(.init(base + [endpoint], arguments: arguments, projectID: project, reusable: false))
    }

    package func read(_ query: ProjectionQuery) async throws -> WatchValue {
        try await client.read(query.forWorkspaceReader(readerID)).decode(WatchValue.self)
    }

    package func group(_ kind: ChecklistGroupKind, _ id: String) async throws -> GroupRecord {
        let arguments = [URLQueryItem(name: kind.selector, value: id)]
        let body = try await read(kind.endpoint, arguments: arguments)
        let groups = try body.requireArray("groups")
        guard groups.count == 1, let value = groups.first else { throw ClientError.stale }
        return try GroupRecord(kind: kind, id: WatchID(project, id), value: value)
    }

    func requireWritableProject() async throws {
        let current = try await read("settings")
        guard current["id"].string.opaqueID == project.opaqueID,
              current["archived"].bool != true else { throw ClientError.stale }
    }

    func verify(_ revisions: [GroupRevision]) async throws {
        for basis in revisions {
            let current = try await group(basis.kind, basis.resourceID)
            guard current.revision == basis.revision else { throw ClientError.stale }
        }
    }

    package func directionCursors(for tickets: [GroupTicket]) async throws -> [String: WatchValue] {
        let concurrency = 8
        var cursors: [String: WatchValue] = [:]
        for start in stride(from: 0, to: tickets.count, by: concurrency) {
            try Task.checkCancellation()
            let batch = tickets[start..<min(start + concurrency, tickets.count)]
            try await addDirections(batch, to: &cursors)
        }
        return cursors
    }

    private func addDirections(_ tickets: ArraySlice<GroupTicket>, to cursors: inout [String: WatchValue]) async throws {
        try await withThrowingTaskGroup(of: (String, String).self) { tasks in
            for ticket in tickets {
                tasks.addTask {
                    let cursor = try await TicketDirections.read(for: ticket.id, using: client,
                                                                 revision: ticket.revision, namespace: readerID.uuidString)
                    return (ticket.id.id, cursor)
                }
            }
            for try await (id, cursor) in tasks { cursors[id] = .string(cursor) }
        }
    }

    func ticketPage(_ query: WatchQuery, cursor: String? = nil) async throws -> WatchTicketPage {
        guard query.project.opaqueID == project.opaqueID else { throw ClientError.invalidRequest }
        let response = try await read(query.request(cursor: cursor))
        return try WatchTicketPage(response, project: project, excluding: [])
    }

    package func epics(cursor: String?) async throws -> (rows: [GroupRecord], next: String?, reset: Bool) {
        let page = try await fetchEpics(client, project: project, cursor: cursor, generation: readerID.uuidString)
        let retained = Set(["id", "kind", "project_id", "key", "name", "archived", "revision"])
        let rows = try page.rows.map { row in
            let summary = WatchValue.object(row.value.fields.filter { retained.contains($0.key) })
            return try GroupRecord(kind: .epic, id: row.id, value: summary)
        }
        return (rows, page.next, page.reset)
    }
}
