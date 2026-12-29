import ChecklistTransport
import Foundation

package struct OwnerTicketContextQuery: Sendable {
    let ticket: WatchID
    let revision: Int64
    let generation: String?

    package init(ticket: WatchID, revision: Int64, generation: String? = nil) {
        self.ticket = ticket
        self.revision = revision
        self.generation = generation
    }

    package func read(using client: ChecklistClient, cursor: String? = nil, reader: UUID? = nil,
                      fresh: Bool = false) async throws -> OwnerTicketContext? {
        let path = ["v1", "projects", ticket.project, "tickets", ticket.id, "context"]
        var arguments = [URLQueryItem(name: "detail_level", value: "full"),
                         .init(name: "expected_revision", value: String(revision))]
        if let cursor { arguments.append(.init(name: "history_cursor", value: cursor)) }
        let query = ProjectionQuery(path, arguments: arguments, projectID: ticket.project,
                                    scopeGeneration: generation, reusable: !fresh)
            .forWorkspaceReader(reader ?? WatchWindowReads.windowID)
        do {
            let response = try await client.read(query).decode(WatchValue.self)
            return try OwnerTicketContext(response, ticket: ticket, revision: revision)
        } catch let error as ClientError where error.isUnavailableProjection { return nil }
    }
}

package struct OwnerTicketContext: Sendable {
    package let value: WatchValue
    package let next: String?
    let ticket: WatchID

    package init(_ value: WatchValue, ticket: WatchID, revision: Int64) throws {
        let task = value["task"]
        guard value["project_id"].string.opaqueID == ticket.project.opaqueID,
              task["project_id"].string.opaqueID == ticket.project.opaqueID,
              task["id"].string.opaqueID == ticket.id.opaqueID,
              task["revision"].integer == revision else { throw WatchIssue.changed }
        let cursor = value["next_history_cursor"].string
        if value["has_more_records"].bool == true, cursor?.isEmpty != false { throw ClientError.invalidResponse }
        self.value = value
        self.ticket = ticket
        next = value["has_more_records"].bool == true ? cursor : nil
    }

    package func rows(_ family: String) -> [WatchValue] {
        value["collections"][family].array.filter { Self.contains($0, on: ticket) }
    }

    package static func contains(_ record: WatchValue, on ticket: WatchID) -> Bool {
        record["project_id"].string.opaqueID == ticket.project.opaqueID &&
            record["task_id"].string.opaqueID == ticket.id.opaqueID
    }
}
