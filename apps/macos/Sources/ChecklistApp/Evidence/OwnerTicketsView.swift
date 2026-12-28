import ChecklistTransport
import Foundation

package struct OwnerTicketPage {
    package struct Ticket: Identifiable {
        package let id: WatchID
        package let key: String
        package let title: String
        let status: String?

        package init(_ row: WatchValue) throws {
            id = try WatchID(row.requiredText("project_id"), row.requiredText("id"))
            key = try row.requiredText("key")
            title = try row.requiredText("title")
            status = row["status_name"].string
        }
    }

    package let count: Int64
    package let rows: [Ticket]
    package let next: String?

    init(_ result: WatchValue) throws {
        let page = result["tickets_page"]
        guard result["schema_version"].integer == 1, let count = page["human_task_count"].integer, count >= 0,
              let more = page["has_more"].bool else { throw ClientError.invalidResponse }
        rows = try page.requireArray("tasks").map(Ticket.init)
        next = page["next_cursor"].string
        self.count = count
        guard more == (next?.isEmpty == false), Set(rows.map(\.id)).count == rows.count else {
            throw ClientError.invalidResponse
        }
    }

    package static func read(_ client: ChecklistClient, cursor: String?, limit: Int = 25, namespace: String? = nil) async throws -> Self {
        let arguments = [
            URLQueryItem(name: "filter", value: filter), .init(name: "limit", value: String(limit)),
            .init(name: "cursor", value: cursor),
        ].filter { $0.value != nil }
        return try await Self(client.ownerRead(["v1", "tickets"], arguments: arguments, namespace: namespace))
    }
    private static var filter: String {
        let json = #"{"view":{"group_by":"status","order_by":"manual","planned_assignee":"human","status_filter":"all","surface":"tickets","tag_filter":"all"}}"#
        return Data(json.utf8).base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }
}

package func currentOwnerTicketCount(using client: ChecklistClient) async throws -> Int {
    try await Int(OwnerTicketPage.read(client, cursor: nil, limit: 1, namespace: "dock-badge").count)
}
