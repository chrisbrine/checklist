import ChecklistOwner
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

    package var supportsDeltaPatch: Bool {
        text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !hasAssigneeFilter && !hasSourceFilter
    }

    private var hasSourceFilter: Bool {
        (sourceProvider != nil && sourceProvider != "none") || externalState != nil
    }

    private var hasAssigneeFilter: Bool {
        (plannedAssignee != nil && plannedAssignee != "all")
            || (actualAssignee != nil && actualAssignee != "all")
    }

    package func matches(_ row: WatchRow) -> Bool {
        matchesSurface(row) && matchesStatus(row) && matchesTags(row) && matchesScope(row)
    }

    package func orderOrGroupChanged(_ updated: WatchRow, over existing: WatchRow, grouped: Bool = false) -> Bool {
        groupChanged(updated, over: existing, grouped: grouped) || orderChanged(updated, over: existing)
    }

    private func matchesSurface(_ row: WatchRow) -> Bool {
        if surface == .trash { return row.isTrashed }
        if row.isTrashed { return false }
        return row.isClosed == (surface.wireSurface == "archived")
    }

    private func matchesStatus(_ row: WatchRow) -> Bool {
        let filter = surface.status ?? status
        if filter == "all" || row.rawCategory == filter { return true }
        if filter != "active", row.statusID == filter.opaqueID { return true }
        return matchesSpecialStatus(filter, row: row)
    }

    private func matchesSpecialStatus(_ filter: String, row: WatchRow) -> Bool {
        switch filter {
        case "archived": return row.isArchived
        case "done": return ["done", "completed"].contains(row.rawCategory)
        case "canceled": return ["canceled", "cancelled"].contains(row.rawCategory)
        case "draft": return row.readiness == "draft" && !row.isClosed
        case "ready": return row.readiness == "ready" && row.rawCategory == "queued"
        default: return false
        }
    }

    private func matchesTags(_ row: WatchRow) -> Bool {
        let rowTags = row.tagIDs
        if !tagIDs.isEmpty {
            let wanted = Set(tagIDs.map(\.opaqueID))
            switch tagMode {
            case .any: return !rowTags.isDisjoint(with: wanted)
            case .all: return wanted.isSubset(of: rowTags)
            case .none: return rowTags.isDisjoint(with: wanted)
            }
        }
        return tag == "all" || rowTags.contains(tag.opaqueID)
    }

    private func matchesScope(_ row: WatchRow) -> Bool {
        matchesGroupFilter(epic, actual: row.value["epic_id"].string.opaqueID)
            && matchesGroupFilter(triage, actual: row.triageID)
            && matchesSourceFilter(row)
            && !hasAssigneeFilter
    }

    private func matchesGroupFilter(_ filter: String?, actual: OpaqueID?) -> Bool {
        guard let filter, filter != "all" else { return true }
        if filter == "none" { return actual == nil }
        return actual == filter.opaqueID
    }

    private func groupChanged(_ updated: WatchRow, over existing: WatchRow, grouped: Bool) -> Bool {
        if updated.triageID != existing.triageID { return true }
        if grouped || existing.triageID != nil || grouping == .status {
            return statusGroupChanged(updated, over: existing)
        }
        return grouping == .epic && updated.epic != existing.epic
    }

    private func statusGroupChanged(_ updated: WatchRow, over existing: WatchRow) -> Bool {
        updated.normalizedCategory != existing.normalizedCategory
            || updated.status != existing.status
            || updated.statusID != existing.statusID
            || updated.isArchived != existing.isArchived
    }

    private func orderChanged(_ updated: WatchRow, over existing: WatchRow) -> Bool {
        switch order {
        case .manual:
            return updated.sortOrder != existing.sortOrder
        case .priority:
            return updated.priority != existing.priority || updated.sortOrder != existing.sortOrder
        case .updated:
            return updated.updatedAt != existing.updatedAt
        }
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

extension WatchRow {
    var isArchived: Bool { value["archived"].bool == true }
    var isTrashed: Bool { value["trashed"].bool == true }
    var triageID: OpaqueID? { value["triage_id"].string.opaqueID }
    var statusID: OpaqueID? { value["status_id"].string.opaqueID }
    var readiness: String? { value["readiness"].string }
    var rawCategory: String { value["status_category"].string ?? "unknown" }
    var sortOrder: Int64? { value["order"].integer ?? value["sort_order"].integer }
    var priority: String? { value["priority"].string }
    var updatedAt: String? { value["updated_at"].string }

    var normalizedCategory: String {
        let raw = rawCategory
        if readiness == "draft" && raw == "queued" { return "draft" }
        switch raw {
        case "in_progress", "working": return "active"
        case "in_review": return "review"
        case "completed": return "done"
        case "cancelled": return "canceled"
        default: return raw
        }
    }

    var isClosedCategory: Bool {
        ["done", "completed", "canceled", "cancelled"].contains(rawCategory)
    }

    package var isClosed: Bool { isArchived || isClosedCategory }

    var tagIDs: Set<OpaqueID> {
        Set(value["tags"].array.compactMap { ($0["id"].string ?? $0.string).opaqueID })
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

package func fetchTicketPages(_ client: ChecklistClient, query: WatchQuery, pages: Int,
                              scope: TicketFetchScope) async throws -> WatchTicketPage {
    let target = min(max(1, pages), 10)
    var accumulated = try await fetchTickets(client, query: query, cursor: nil, scope: scope).page
    var remaining = target - 1
    while remaining > 0, let cursor = accumulated.next {
        let step = try await fetchTickets(client, query: query, cursor: cursor, scope: scope)
        if step.reset { return step.page }
        if step.page.next.opaqueID == cursor.opaqueID { break }
        accumulated = accumulated.appending(step.page)
        remaining -= 1
    }
    return accumulated
}

extension WatchModel {
    func planDelta(
        _ ids: [WatchID], fetched: [WatchID: WatchRow], on page: WatchTicketPage
    ) -> (updates: [WatchRow], removals: Set<WatchID>)? {
        if query.supportsDeltaPatch == false { return nil }
        let existingByID = Dictionary(uniqueKeysWithValues: page.tasks.map { ($0.id, $0) })
        var updates: [WatchRow] = []
        var removals = Set<WatchID>()
        for id in ids {
            let updated = matchingDeltaRow(fetched[id])
            guard let existing = existingByID[id] else {
                if updated != nil { return nil }
                continue
            }
            let grouped = existing.triageID != nil || page.isGroupedMember(id)
            guard let updated else {
                if grouped { return nil }
                removals.insert(id)
                continue
            }
            if query.orderOrGroupChanged(updated, over: existing, grouped: grouped) { return nil }
            updates.append(updated)
        }
        return (updates, removals)
    }

    private func matchingDeltaRow(_ row: WatchRow?) -> WatchRow? {
        row.flatMap { query.matches($0) ? $0 : nil }
    }

    func readDeltaTasks(
        _ ids: [WatchID], client: ChecklistClient
    ) async throws -> (rows: [WatchID: WatchRow], scoped: Int64?)? {
        let grouped = Dictionary(grouping: ids, by: \.project)
        var rows: [WatchID: WatchRow] = [:]
        var scoped: Int64?
        for (project, projectIDs) in grouped {
            guard let page = try await readProjectDelta(project, ids: projectIDs.map(\.id), client: client) else {
                return nil
            }
            for row in page.tasks { rows[row.id] = row }
            if query.project?.opaqueID == project.opaqueID { scoped = page.scoped }
        }
        return (rows, scoped)
    }

    private func readProjectDelta(
        _ project: String, ids: [String], client: ChecklistClient
    ) async throws -> WatchTicketPage? {
        let scopeGen = projectGeneration(project)
        let req = try query.deltaRequest(ids: ids, projectOverride: project, generation: scopeGen,
                                         includeSources: supportsSourcesFacet)
        do {
            let raw = try await WatchWindowReads.$windowID.withValue(windowID) {
                try await client.readWatchProjection(req).decode(WatchValue.self)
            }
            let page = try WatchTicketPage(raw, project: project, excluding: deniedProjects)
            let requested = Set(ids.map(\.opaqueID))
            guard !page.tasks.contains(where: { !requested.contains($0.id.id.opaqueID) }) else { return nil }
            return page
        } catch let error as ClientError where error.isUnavailableProjection || error == .invalidResponse {
            return nil
        }
    }
}
