import ChecklistTransport
import Foundation

extension WatchQuery {
    package func request(cursor: String? = nil, generation: String? = nil, surfaceOverride: String? = nil,
                         includeSources: Bool = false) throws -> ProjectionQuery {
        var args = [
            try watchTicketFilter(["view": .object(viewFields(surfaceOverride, includeSources: includeSources))]),
            URLQueryItem(name: "limit", value: "25"),
            URLQueryItem(name: "locale", value: locale),
        ]
        if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(.init(name: "text", value: text))
        }
        if let cursor {
            args.append(.init(name: "cursor", value: cursor))
            args.append(.init(name: "facets", value: "none"))
        }
        return .init(project.map { ["v1", "projects", $0, "tickets"] } ?? ["v1", "tickets"],
                     arguments: args, projectID: project, scopeGeneration: generation)
    }

    package func deltaRequest(
        ids: [String], projectOverride: String? = nil, generation: String? = nil,
        surfaceOverride: String? = nil, includeSources: Bool = false
    ) throws -> ProjectionQuery {
        let targetProject = projectOverride ?? project
        let args = [
            try watchTicketFilter(["view": .object(viewFields(surfaceOverride, includeSources: includeSources))]),
            URLQueryItem(name: "ids", value: ids.joined(separator: ",")),
            URLQueryItem(name: "facets", value: "none"),
            URLQueryItem(name: "locale", value: locale),
        ]
        return .init(targetProject.map { ["v1", "projects", $0, "tickets"] } ?? ["v1", "tickets"],
                     arguments: args, projectID: targetProject, scopeGeneration: generation)
    }

    private func viewFields(_ surfaceOverride: String?, includeSources: Bool = false) -> [String: WatchValue] {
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
        for (key, value) in sourceWireFields(includeSources: includeSources) { fields[key] = value }
        return fields
    }
}

package func watchTicketFilter(_ fields: [String: WatchValue]) throws -> URLQueryItem {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    return URLQueryItem(name: "filter", value: try encoder.encode(fields).base64URL)
}
