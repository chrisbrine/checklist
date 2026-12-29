import ChecklistTransport

package enum TicketDirections {
    package static func read(
        for ticket: WatchID, using client: ChecklistClient, revision: Int64? = nil, namespace: String? = nil
    ) async throws -> String {
        let path = ["v1", "projects", ticket.project, "tickets", ticket.id, "context"]
        let packet = try await client.ownerRead(path, project: ticket.project, namespace: namespace)
        let row = packet["task"]
        guard row["id"].string.opaqueID == ticket.id.opaqueID,
              packet["project_id"].string.opaqueID == ticket.project.opaqueID,
              revision.map({ $0 == row["revision"].integer }) != false else { throw ClientError.stale }
        return try packet.requiredText("direction_cursor")
    }
}
