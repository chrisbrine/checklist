import ChecklistTransport
import SwiftUI

package struct OwnerResponseDelivery: View {
    package struct Source: Hashable {
        package let ticket: WatchID
        package let message: OpaqueID

        package init(ticket: WatchID, message: OpaqueID) { (self.ticket, self.message) = (ticket, message) }

        package func read(using client: ChecklistClient, namespace: String? = nil) async throws -> [String] {
            let query = ProjectionQuery(["v1", "projects", ticket.project, "messages", message.rawValue, "deliveries"],
                                        arguments: [.init(name: "task_id", value: ticket.id)],
                                        projectID: ticket.project, scopeGeneration: namespace)
            let result: WatchValue
            do { result = try await client.read(query).decode(WatchValue.self) }
            catch let error as ClientError where error.isUnavailableProjection { return [] }
            let rows = try result.requireArray("deliveries")
            guard result["message_id"].string.opaqueID == message,
                  result["task_id"].string.opaqueID == ticket.id.opaqueID,
                  rows.allSatisfy({ $0["message_id"].string.opaqueID == message &&
                                   $0["project_id"].string.opaqueID == ticket.project.opaqueID })
            else { throw WatchIssue.changed }
            if rows.isEmpty, result["delivery_status"].string == "saved_for_pickup" {
                return ["Saved on the ticket for pickup"]
            }
            let delivery = OwnerDelivery.rows(result)
            guard delivery.count == rows.count else { throw ClientError.invalidResponse }
            return delivery.map { "\($0.name) · \($0.title)" }
        }
    }

    let client: ChecklistClient
    let source: Source
    @Environment(\.ownerInboxReadNamespace) private var namespace
    @State private var details: [String]?
    @State private var loadID: UUID?

    package init(client: ChecklistClient, source: Source) { (self.client, self.source) = (client, source) }

    package var body: some View {
        VStack(alignment: .leading) {
            if let details {
                if details.isEmpty { Text("No delivery details").foregroundStyle(.secondary) }
                ForEach(details.indices, id: \.self) { Text(details[$0]).textSelection(.enabled) }
            }
            Button(details == nil ? "Load delivery details" : "Refresh delivery details") { loadID = UUID() }
        }
        .task(id: loadID) {
            guard loadID != nil else { return }
            details = nil
            do {
                let result = try await source.read(using: client, namespace: namespace)
                try Task.checkCancellation()
                details = result
            } catch {
                if !Task.isCancelled { details = [ownerIssue(error)] }
            }
        }
    }
}
