import ChecklistTransport
import Foundation

enum InboxStatus: String, CaseIterable, Sendable {
    case open, snoozed, answered
}

struct InboxEntry: Identifiable, Equatable, Sendable {
    enum Kind: String, CaseIterable, Sendable {
        case request, approval, review, media

        var title: String {
            switch self {
            case .request: "Requests"
            case .approval: "Approvals"
            case .review, .media: "Reviews"
            }
        }
    }

    struct ID: Hashable, Sendable {
        let project: String?
        let kind: Kind
        let id: String

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.project.opaqueID == rhs.project.opaqueID && lhs.kind == rhs.kind && lhs.id.opaqueID == rhs.id.opaqueID
        }

        func hash(into hasher: inout Hasher) {
            hasher.combine(project.opaqueID)
            hasher.combine(kind)
            hasher.combine(id.opaqueID)
        }
    }

    let id: ID
    let title: String
    let projectName: String
    let taskID: String?
    let ticketKey: String?
    let requester: String?
    let blocking: Bool
    let status: InboxStatus
    let record: WatchValue

    init(_ row: WatchValue) throws {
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

    init(recoveringDecision reference: MediaDecisionHistory.Reference) {
        id = .init(project: reference.project, kind: .media, id: reference.item)
        title = "Media decision · \(reference.item)"
        projectName = reference.project
        taskID = nil
        ticketKey = nil
        requester = nil
        blocking = false
        status = .answered
        record = .object(["round_id": .string(reference.round), "round_state": .string("open"),
                          "target_id": .string(reference.target)])
    }

    func requiredProject() throws -> String {
        guard let project = id.project else { throw ClientError.invalidResponse }
        return project
    }
}

struct OwnerInboxPage: Sendable {
    let entries: [InboxEntry]
    let actionableCount: Int
    let next: String?

    init(_ inbox: WatchValue, status: InboxStatus, isFirstPage: Bool) throws {
        guard inbox["version"].integer == 1, inbox["status"].string == status.rawValue,
              let count = inbox["actionable_count"].integer, count >= 0,
              let more = inbox["has_more"].bool else { throw ClientError.invalidResponse }
        actionableCount = Int(count)
        next = inbox["next_cursor"].string
        entries = try inbox.requireArray("rows").map(InboxEntry.init)
        guard Set(entries.map(\.id)).count == entries.count, entries.count <= 50,
              entries.allSatisfy({ $0.status == status }), more == (next?.isEmpty == false),
              !more || !entries.isEmpty,
              status != .open || entries.count <= actionableCount,
              status != .open || !isFirstPage || (more ? entries.count < actionableCount : entries.count == actionableCount)
        else { throw ClientError.invalidResponse }
    }

    static func read(_ client: ChecklistClient, status: InboxStatus, cursor: String? = nil) async throws -> Self {
        let arguments = query(status) + [URLQueryItem(name: "cursor", value: cursor)].filter { $0.value != nil }
        let result = try await client.ownerRead(["v1", "workspace"], arguments: arguments)
        return try .init(result["owner_inbox"], status: status, isFirstPage: cursor == nil)
    }

    static func approval(_ client: ChecklistClient, for entry: InboxEntry) async throws -> WatchValue {
        var arguments = query(.open) + [
            .init(name: "owner_inbox_id", value: entry.id.id),
            .init(name: "owner_inbox_kind", value: "approval"),
        ]
        if let project = entry.id.project { arguments.append(.init(name: "owner_inbox_project_id", value: project)) }
        let result = try await client.ownerRead(["v1", "workspace"], project: entry.id.project, arguments: arguments)
        let rows = try result["owner_inbox"].requireArray("rows").map(InboxEntry.init)
        guard let match = rows.first, rows.count == 1, match.id == entry.id, match.status == .open else {
            throw WatchIssue.changed
        }
        return match.record["approval"]
    }

    private static func query(_ status: InboxStatus) -> [URLQueryItem] {
        [.init(name: "surface", value: "requests"), .init(name: "owner_inbox_status", value: status.rawValue),
         .init(name: "limit", value: "50")]
    }
}
