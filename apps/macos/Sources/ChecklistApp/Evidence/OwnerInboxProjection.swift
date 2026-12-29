import ChecklistTransport
import Foundation

package enum InboxStatus: String, CaseIterable, Sendable {
    case open, snoozed, answered
}

package struct InboxEntry: Identifiable, Equatable, Sendable {
    package enum Kind: String, CaseIterable, Sendable {
        case request, approval, review, media

        package var title: String {
            switch self {
            case .request: "Requests"
            case .approval: "Approvals"
            case .review, .media: "Reviews"
            }
        }
    }

    package struct ID: Hashable, Sendable {
        package let project: String?
        package let kind: Kind
        package let id: String

        package init(project: String?, kind: Kind, id: String) {
            self.project = project
            self.kind = kind
            self.id = id
        }

        package static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.project.opaqueID == rhs.project.opaqueID && lhs.kind == rhs.kind && lhs.id.opaqueID == rhs.id.opaqueID
        }

        package func hash(into hasher: inout Hasher) {
            hasher.combine(project.opaqueID)
            hasher.combine(kind)
            hasher.combine(id.opaqueID)
        }
    }

    package let id: ID
    package let title: String
    package let projectName: String
    package let taskID: String?
    package let ticketKey: String?
    package let requester: String?
    package let blocking: Bool
    package let status: InboxStatus
    package let record: WatchValue

    package init(_ row: WatchValue) throws {
        guard let kind = row["kind"].string.flatMap(Kind.init),
              let status = row["status"].string.flatMap(InboxStatus.init),
              kind == .request || status == .open else { throw ClientError.invalidResponse }
        let project = kind == .approval && row["project_id"] == .null ? nil : try row.requiredText("project_id")
        id = try .init(project: project, kind: kind, id: row.requiredText("id"))
        title = try row.requiredText("title")
        projectName = project == nil ? "Installation" : try row.requiredText("project_name")
        taskID = row["task_id"].string
        ticketKey = row["task_key"].string
        requester = row["requester_display"].string
        blocking = row["blocking"].bool ?? false
        self.status = status
        record = row
        switch kind {
        case .request, .approval: break
        case .review:
            _ = try row.requiredText("request_id")
            _ = try row.requiredText("task_id")
        case .media:
            _ = try row.requiredText("round_id")
            _ = try row.requiredText("target_id")
            guard row["request_id"] == .null else { throw ClientError.invalidResponse }
            switch row["round_state"].string {
            case "draft":
                guard row["review_in_draft"].bool == true, row["publication_ready"].bool == true else {
                    throw ClientError.invalidResponse
                }
            case "open": break
            default: throw ClientError.invalidResponse
            }
        }
    }

    package init(mediaReceipt project: String, round: String, item: String, target: String) {
        id = .init(project: project, kind: .media, id: item)
        title = "Media decision · \(item)"
        projectName = project
        taskID = nil
        ticketKey = nil
        requester = nil
        blocking = false
        status = .answered
        record = .object(["round_id": .string(round), "round_state": .string("open"),
                          "target_id": .string(target)])
    }

    package func requiredProject() throws -> String {
        guard let project = id.project else { throw ClientError.invalidResponse }
        return project
    }
}

package struct OwnerInboxPage: Sendable {
    package let entries: [InboxEntry]
    package let actionableCount: Int
    package let next: String?
    package let total: Int?

    package init(_ inbox: WatchValue, status: InboxStatus, isFirstPage: Bool, searching: Bool = false) throws {
        guard inbox["version"].integer == 1, inbox["status"].string == status.rawValue,
              let count = inbox["actionable_count"].integer, count >= 0,
              let more = inbox["has_more"].bool else { throw ClientError.invalidResponse }
        actionableCount = Int(count)
        next = inbox["next_cursor"].string
        total = searching ? inbox["total"].integer.map(Int.init) : nil
        entries = try inbox.requireArray("rows").map(InboxEntry.init)
        try validate(status: status, more: more, isFirstPage: isFirstPage, searching: searching)
    }

    private func validate(status: InboxStatus, more: Bool, isFirstPage: Bool, searching: Bool) throws {
        guard Set(entries.map(\.id)).count == entries.count, entries.count <= 50, !more || !entries.isEmpty,
              entries.allSatisfy({ $0.status == status }), more == (next?.isEmpty == false),
              !searching || (total != nil && entries.allSatisfy { $0.id.kind == .request }) else {
            throw ClientError.invalidResponse
        }
        if let expected = total ?? (status == .open ? actionableCount : nil) {
            let validCount = more ? entries.count < expected : entries.count <= expected
            guard validCount, !isFirstPage || more || entries.count == expected else { throw ClientError.invalidResponse }
        }
    }

    package static func read(_ client: ChecklistClient, status: InboxStatus, cursor: String? = nil,
                     namespace: String? = nil, text: String? = nil) async throws -> Self {
        if let text, text.utf8.count > 4_000 || text.utf8.contains(0) { throw ClientError.invalidRequest }
        let arguments = query(status) + [URLQueryItem(name: "cursor", value: cursor), .init(name: "text", value: text)]
            .filter { $0.value != nil }
        let result = try await client.ownerRead(["v1", "workspace"], arguments: arguments, namespace: namespace)
        return try .init(result["owner_inbox"], status: status, isFirstPage: cursor == nil, searching: text != nil)
    }

    package static func count(_ client: ChecklistClient, namespace: String?) async throws -> Int {
        let result = try await client.ownerRead(["v1", "workspace"], arguments: query(.open, limit: "1"),
                                                namespace: namespace, reusable: true)
        return try Self(result["owner_inbox"], status: .open, isFirstPage: true).actionableCount
    }

    package static func approval(_ client: ChecklistClient, for entry: InboxEntry) async throws -> WatchValue {
        try await exact(client, id: entry.id, status: .open).record["approval"]
    }

    package static func exact(_ client: ChecklistClient, id: InboxEntry.ID, status: InboxStatus,
                      namespace: String? = nil) async throws -> InboxEntry {
        var arguments = query(status) + [
            .init(name: "owner_inbox_id", value: id.id),
            .init(name: "owner_inbox_kind", value: id.kind.rawValue),
        ]
        if let project = id.project { arguments.append(.init(name: "owner_inbox_project_id", value: project)) }
        let result = try await client.ownerRead(["v1", "workspace"], project: id.project, arguments: arguments,
                                                namespace: namespace)
        let rows = try result["owner_inbox"].requireArray("rows").map(InboxEntry.init)
        guard let match = rows.first, rows.count == 1, match.id == id, match.status == status else {
            throw WatchIssue.changed
        }
        return match
    }

    private static func query(_ status: InboxStatus, limit: String = "50") -> [URLQueryItem] {
        [.init(name: "surface", value: "requests"), .init(name: "owner_inbox_status", value: status.rawValue),
         .init(name: "limit", value: limit)]
    }
}
