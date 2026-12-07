import ChecklistTransport
import SwiftUI

struct OwnerResponseDelivery: View {
    struct Source: Hashable {
        let ticket: WatchID
        let message: OpaqueID

        func read(using client: ChecklistClient) async throws -> [String] {
            let result = try await client.ownerRead(
                ["v1", "projects", ticket.project, "messages", message.rawValue, "deliveries"],
                project: ticket.project, arguments: [.init(name: "task_id", value: ticket.id)]
            )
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
    @State private var details: [String]?
    var body: some View {
        if let details {
            ForEach(details.indices, id: \.self) { Text(details[$0]).textSelection(.enabled) }
        }
        Button(details == nil ? "Load delivery details" : "Refresh delivery details") {
            Task {
                do { details = try await source.read(using: client) }
                catch { details = [ownerIssue(error)] }
            }
        }
    }
}
