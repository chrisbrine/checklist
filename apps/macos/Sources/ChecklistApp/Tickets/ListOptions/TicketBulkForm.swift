import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package enum TicketBulkKind: String, CaseIterable, Identifiable, Sendable {
    case status = "Status"
    case tags = "Tags"
    case assignee = "Planned assignee"
    case epic = "Primary Epic"
    case triage = "Triage"
    case archive = "Archive"

    package var id: Self { self }
}

package struct TicketBulkForm: Equatable {
    package var kind = TicketBulkKind.status
    package var status = "queue"
    package var removingTags = false
    package var tags: Set<OpaqueID> = []
    package var assignee = "unassigned"
    package var group = ""
    package var triageAction = "add"
    package var archiveAction = "archive"
    package var reason = ""

    package init(kind: TicketBulkKind = .status) {
        self.kind = kind
    }

    private var trimmedReason: String { reason.trimmingCharacters(in: .whitespacesAndNewlines) }
    package var isReadinessStatus: Bool { status == "ready" || status == "draft" }
    package var reasonRequired: Bool { ["cancel", "reopen"].contains(status) }

    package var confirmationVerb: String {
        switch kind {
        case .status:
            if status == "ready" { return "Mark Ready for" }
            if status == "draft" { return "Move to Draft for" }
            return status.capitalized
        case .archive: return archiveAction.capitalized
        case .tags: return removingTags ? "Remove tags from" : "Add tags to"
        case .assignee: return "Change assignee for"
        case .epic: return "Move"
        case .triage: return triageAction == "add" ? "Add" : "Remove"
        }
    }

    package func change(sessions: [TicketSessionChoice]) -> TicketBulkChange? {
        let fields: [String: WatchValue]?
        switch kind {
        case .status: fields = statusFields
        case .tags: fields = tagFields
        case .assignee: fields = assignmentFields(sessions)
        case .epic: fields = group.isEmpty ? nil : ["kind": .string("epic"), "epic_id": .string(group)]
        case .triage:
            fields = group.isEmpty ? nil : ["kind": .string("triage"), "triage_id": .string(group), "action": .string(triageAction)]
        case .archive: fields = ["kind": .string("archive"), "action": .string(archiveAction)]
        }
        return fields.map { .edit(.object($0)) }
    }

    private var statusFields: [String: WatchValue]? {
        if isReadinessStatus { return ["kind": .string("readiness"), "to": .string(status)] }
        guard (!reasonRequired || !trimmedReason.isEmpty), trimmedReason.utf8.count <= 4000 else { return nil }
        var fields: [String: WatchValue] = ["kind": .string("status"), "action": .string(status)]
        if !trimmedReason.isEmpty { fields["reason"] = .string(trimmedReason) }
        return fields
    }

    private var tagFields: [String: WatchValue]? {
        guard !tags.isEmpty, tags.count <= 200 else { return nil }
        let ids = tags.map(\.rawValue).sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
        let key = removingTags ? "remove" : "add"
        return ["kind": .string("tags"), key: .array(ids.map(WatchValue.string))]
    }

    private func assignmentFields(_ sessions: [TicketSessionChoice]) -> [String: WatchValue]? {
        guard trimmedReason.utf8.count <= 2000 else { return nil }
        let target: WatchValue
        if ["human", "unassigned"].contains(assignee) {
            target = .string(assignee)
        } else {
            guard let worker = sessions.first(where: { $0.id.id.opaqueID == assignee.opaqueID }) else { return nil }
            target = .object(["kind": .string("agent"), "session_id": .string(worker.id.id), "provider": .string(worker.provider)])
        }
        var fields: [String: WatchValue] = ["kind": .string("assignee"), "planned_assignee": target]
        if !trimmedReason.isEmpty { fields["assignment_reason"] = .string(trimmedReason) }
        return fields
    }
}

package struct TicketBulkOptionPage {
    package let rows: [WatchRow]
    package let next: String?

    package static func read(_ client: ChecklistClient, project: String, kind: TicketBulkKind,
                     cursor: String? = nil) async throws -> Self {
        let endpoint = switch kind {
        case .tags: "taxonomy"
        case .epic: "epics"
        case .triage: "triages"
        default: ""
        }
        guard !endpoint.isEmpty else { throw ClientError.invalidRequest }
        var arguments: [URLQueryItem] = []
        if kind != .tags { arguments.append(.init(name: "limit", value: "25")) }
        if let cursor { arguments.append(.init(name: "cursor", value: cursor)) }
        let data = try await client.ownerRead(["v1", "projects", project, endpoint], project: project, arguments: arguments)
        let records = try data.requireArray(kind == .tags ? "tags" : "groups")
        let rows = records.compactMap { WatchRow($0, project: project) }.filter {
            $0.value["archived"].bool != true && $0.value["retired"].bool != true
        }
        return .init(rows: rows, next: data["next_cursor"].string)
    }
}
