import ChecklistOwner
import ChecklistTransport
import Foundation

extension WatchQuery {
    package func request(cursor: String? = nil, generation: String? = nil, surfaceOverride: String? = nil) throws -> ProjectionQuery {
        var args = [
            try watchTicketFilter(["view": .object(viewFields(surfaceOverride))]),
            URLQueryItem(name: "limit", value: "25"),
            URLQueryItem(name: "locale", value: locale),
        ]
        if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(.init(name: "text", value: text))
        }
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        return .init(project.map { ["v1", "projects", $0, "tickets"] } ?? ["v1", "tickets"],
                     arguments: args, projectID: project, scopeGeneration: generation)
    }

    private func viewFields(_ surfaceOverride: String?) -> [String: WatchValue] {
        var fields: [String: WatchValue] = [
            "surface": .string(surfaceOverride ?? surface.wireSurface),
            "status_filter": .string(surface.status ?? status), "tag_filter": .string(tag),
            "group_by": .string(grouping.rawValue), "order_by": .string(order.rawValue),
        ]
        fields["epic_id"] = epic.map(WatchValue.string)
        fields["triage_id"] = triage.map(WatchValue.string)
        fields["planned_assignee"] = plannedAssignee.map(WatchValue.string)
        fields["actual_assignee"] = actualAssignee.map(WatchValue.string)
        if !tagIDs.isEmpty {
            fields["tag_ids"] = .array(tagIDs.map(WatchValue.string))
            fields["tag_mode"] = .string(tagMode.rawValue)
        }
        return fields
    }
}

package func watchTicketFilter(_ fields: [String: WatchValue]) throws -> URLQueryItem {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    let encoded = try encoder.encode(fields).base64EncodedString()
        .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: "=", with: "")
    return URLQueryItem(name: "filter", value: encoded)
}
