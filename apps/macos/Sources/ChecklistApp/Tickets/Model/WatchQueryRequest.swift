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
        if let cursor {
            args.append(.init(name: "cursor", value: cursor))
            args.append(.init(name: "facets", value: "none"))
        }
        return .init(project.map { ["v1", "projects", $0, "tickets"] } ?? ["v1", "tickets"],
                     arguments: args, projectID: project, scopeGeneration: generation)
    }

    package func deltaRequest(
        ids: [String], projectOverride: String? = nil, generation: String? = nil, surfaceOverride: String? = nil
    ) throws -> ProjectionQuery {
        let targetProject = projectOverride ?? project
        let args = [
            try watchTicketFilter(["view": .object(viewFields(surfaceOverride))]),
            URLQueryItem(name: "ids", value: ids.joined(separator: ",")),
            URLQueryItem(name: "facets", value: "none"),
            URLQueryItem(name: "locale", value: locale),
        ]
        return .init(targetProject.map { ["v1", "projects", $0, "tickets"] } ?? ["v1", "tickets"],
                     arguments: args, projectID: targetProject, scopeGeneration: generation)
    }

    package var supportsDeltaPatch: Bool {
        text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    package func matches(_ row: WatchRow) -> Bool {
        matchesSurface(row) && matchesStatus(row) && matchesTags(row) && matchesScope(row)
    }

    package func orderOrGroupChanged(_ updated: WatchRow, over existing: WatchRow) -> Bool {
        groupChanged(updated, over: existing) || orderChanged(updated, over: existing)
    }

    private func matchesSurface(_ row: WatchRow) -> Bool {
        if surface == .trash { return row.isTrashed }
        if row.isTrashed { return false }
        let closed = row.isArchived || row.isClosedCategory
        return closed == (surface.wireSurface == "archived")
    }

    private func matchesStatus(_ row: WatchRow) -> Bool {
        let filter = surface.status ?? status
        if filter == "all" { return true }
        if filter == "archived" { return row.isArchived }
        return filter.opaqueID == row.normalizedCategory.opaqueID
            || row.value["status_id"].string.opaqueID == filter.opaqueID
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
        if let epic, row.value["epic_id"].string.opaqueID != epic.opaqueID { return false }
        if let triage, row.triageID != triage.opaqueID { return false }
        if let planned = plannedAssignee, planned != "all",
           row.plannedAssigneeKey != planned.opaqueID { return false }
        if let actual = actualAssignee, actual != "all",
           row.actualAssigneeKey != actual.opaqueID { return false }
        return true
    }

    private func groupChanged(_ updated: WatchRow, over existing: WatchRow) -> Bool {
        if updated.triageID != existing.triageID { return true }
        switch grouping {
        case .status:
            return updated.normalizedCategory != existing.normalizedCategory
                || updated.status != existing.status
                || updated.isArchived != existing.isArchived
        case .epic:
            return updated.epic != existing.epic
        case .none:
            return false
        }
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

extension WatchRow {
    var isArchived: Bool { value["archived"].bool == true }
    var isTrashed: Bool { value["trashed"].bool == true }
    var triageID: OpaqueID? { value["triage_id"].string.opaqueID }
    var sortOrder: Int64? { value["order"].integer ?? value["sort_order"].integer }
    var priority: String? { value["priority"].string }
    var updatedAt: String? { value["updated_at"].string }

    var normalizedCategory: String {
        let raw = category
        if value["readiness"].string == "draft" && raw == "queued" { return "draft" }
        switch raw {
        case "in_progress", "working": return "active"
        case "in_review": return "review"
        case "completed": return "done"
        case "cancelled": return "canceled"
        default: return raw
        }
    }

    var isClosedCategory: Bool {
        normalizedCategory == "done" || normalizedCategory == "canceled"
    }

    var tagIDs: Set<OpaqueID> {
        Set(value["tags"].array.compactMap { ($0["id"].string ?? $0.string).opaqueID })
    }

    var plannedAssigneeKey: OpaqueID? {
        let field = value["planned_assignee"]
        return (field["label"].string ?? field["kind"].string ?? field.string).opaqueID
    }

    var actualAssigneeKey: OpaqueID? {
        (value["holder_display"].string ?? value["actual_assignee"].string ?? value["assignee_display"].string).opaqueID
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

package func fetchTicketPages(_ client: ChecklistClient, query: WatchQuery, pages: Int, generation: String?,
                              denied: Set<OpaqueID>) async throws -> WatchTicketPage {
    let target = min(max(1, pages), 10)
    var accumulated = try await fetchTickets(client, query: query, cursor: nil, generation: generation, denied: denied).page
    var remaining = target - 1
    while remaining > 0, let cursor = accumulated.next {
        let step = try await fetchTickets(client, query: query, cursor: cursor, generation: generation, denied: denied)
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
        let existingByID = Dictionary(uniqueKeysWithValues: page.tasks.map { ($0.id, $0) })
        var updates: [WatchRow] = []
        var removals = Set<WatchID>()
        for id in ids {
            let updated = fetched[id].flatMap { query.matches($0) ? $0 : nil }
            guard let existing = existingByID[id] else {
                if updated != nil { return nil }
                continue
            }
            guard let updated else { removals.insert(id); continue }
            if query.orderOrGroupChanged(updated, over: existing) { return nil }
            updates.append(updated)
        }
        return (updates, removals)
    }

    func readDeltaTasks(
        _ ids: [WatchID], client: ChecklistClient
    ) async throws -> (rows: [WatchID: WatchRow], scoped: Int64?)? {
        if ids.count == 1 {
            guard let row = try await readSingleTaskRow(ids[0], client: client) else { return nil }
            return ([row.id: row], nil)
        }
        return try await readBatchedDeltaTasks(ids, client: client)
    }

    private func readSingleTaskRow(_ id: WatchID, client: ChecklistClient) async throws -> WatchRow? {
        let scopeGen = projectGeneration(id.project)
        do {
            let response = try await WatchWindowReads.$windowID.withValue(windowID) {
                try await client.watchRead(["v1", "projects", id.project, "tickets", id.id],
                                           project: id.project, generation: scopeGen)
            }
            let record = response["task"].fields.isEmpty ? response : response["task"]
            return WatchRow(record, project: id.project)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }

    private func readBatchedDeltaTasks(
        _ ids: [WatchID], client: ChecklistClient
    ) async throws -> (rows: [WatchID: WatchRow], scoped: Int64?)? {
        let grouped = Dictionary(grouping: ids, by: \.project)
        var rows: [WatchID: WatchRow] = [:]
        var scoped: Int64?
        for (project, projectIDs) in grouped {
            let scopeGen = projectGeneration(project)
            let req = try query.deltaRequest(ids: projectIDs.map(\.id), projectOverride: project, generation: scopeGen)
            let raw: WatchValue
            do {
                raw = try await WatchWindowReads.$windowID.withValue(windowID) {
                    try await client.readWatchProjection(req).decode(WatchValue.self)
                }
            } catch let error as ClientError where error.isUnavailableProjection { return nil }
            let page = try WatchTicketPage(raw, project: project, excluding: deniedProjects)
            for row in page.tasks { rows[row.id] = row }
            if query.project?.opaqueID == project.opaqueID { scoped = page.scoped }
        }
        return (rows, scoped)
    }
}
