import ChecklistOwner
import ChecklistTransport
import Foundation

package enum MediaLinkTarget {
    case round(WatchValue), item(WatchValue)

    package func command(ticket: String?) throws -> MediaCommand {
        let record = switch self { case .round(let row), .item(let row): row }
        let id = try record.requiredText("id")
        var fields: [String: WatchValue] = [
            "expected_revision": .integer(try record.requiredRevision()), "task_id": ticket.map(WatchValue.string) ?? .null
        ]
        switch self {
        case .round:
            fields["round_id"] = .string(id)
            return .init(title: "Update linked ticket", method: "media_round_link_task", subject: id, fields: fields)
        case .item:
            fields["round_id"] = .string(try record.requiredText("round_id"))
            fields["item_id"] = .string(id)
            return .init(title: "Update linked ticket", method: "media_item_link_task", subject: id, fields: fields)
        }
    }
}

extension MediaClient {
    package func tickets(text: String, after cursor: String?) async throws -> WatchValue {
        var args = [URLQueryItem(name: "limit", value: "25")]
        if !text.isEmpty { args.append(.init(name: "text", value: text)) }
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        return try await client.ownerRead(["v1", "projects", project, "tickets"], project: project, arguments: args)
    }
}
