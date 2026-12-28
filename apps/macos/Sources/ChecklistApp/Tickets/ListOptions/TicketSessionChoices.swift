import ChecklistOwner
import ChecklistTransport
import Foundation

package struct TicketSessionChoice: Identifiable, Equatable, Sendable {
    package let id: WatchID
    package let provider: String
    package let label: String

    package init?(_ row: WatchValue, project: String) {
        guard row["project_id"].string.opaqueID == project.opaqueID, row["state"].string == "active",
              let id = row["id"].string, !id.isEmpty, let provider = row["provider"].string,
              !provider.isEmpty else { return nil }
        self.id = .init(project, id)
        self.provider = provider
        label = row.text("label") ?? provider.capitalized
    }

    package static func load(_ client: ChecklistClient, project: String) async throws -> [Self] {
        let data = try await client.ownerRead(["v1", "projects", project, "sessions"], project: project)
        return try data.requireArray("sessions").compactMap { Self($0, project: project) }
    }
}
