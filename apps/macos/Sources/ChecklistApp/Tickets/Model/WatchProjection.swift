import ChecklistOwner
import ChecklistTransport
import Foundation

package enum WatchLoad<Value> {
    case loading, loaded(Value), failed(WatchIssue)

    package var value: Value? { if case .loaded(let value) = self { value } else { nil } }
    package var isLoading: Bool { if case .loading = self { true } else { false } }
    package var isStale: Bool { if case .failed(.stale) = self { true } else { false } }

    package func map<T>(_ transform: (Value) -> T) -> WatchLoad<T> {
        switch self {
        case .loading: .loading
        case .loaded(let value): .loaded(transform(value))
        case .failed(let issue): .failed(issue)
        }
    }
}

package struct WatchRow: Identifiable, Equatable, Sendable {
    package let id: WatchID
    package let value: WatchValue

    package init?(_ value: WatchValue, project: String? = nil) {
        guard let id = value["id"].string, !id.isEmpty,
              let scope = value["project_id"].string ?? project, !scope.isEmpty,
              project == nil || project.opaqueID == scope.opaqueID else { return nil }
        self.init(id: WatchID(scope, id), value: value)
    }

    private init(id: WatchID, value: WatchValue) {
        self.id = id
        self.value = value
    }

    fileprivate var pageMemberIDs: [OpaqueID] {
        value["page_member_ids"].array.compactMap { $0.string.opaqueID }
    }

    fileprivate func removingMembers(_ removed: Set<WatchID>) -> Self {
        guard !removed.isEmpty else { return self }
        var fields = value.fields
        let kept = value["page_member_ids"].array.filter { item in
            guard let memberID = item.string else { return true }
            return !removed.contains(WatchID(id.project, memberID))
        }
        fields["page_member_ids"] = .array(kept)
        return Self(id: id, value: .object(fields))
    }

    fileprivate func includingMembers(from other: Self) -> Self {
        var fields = value.fields
        var seen = Set<OpaqueID>()
        fields["page_member_ids"] = .array(
            (value["page_member_ids"].array + other.value["page_member_ids"].array).filter {
                guard let member = $0.string.opaqueID else { return false }
                return seen.insert(member).inserted
            }
        )
        return Self(id: id, value: .object(fields))
    }

    package var title: String { value.text("title", "name", "key") ?? id.id }
    package var category: String { value["status_category"].string ?? "unknown" }
    package var status: String { value.text("status_name", "status", "status_category") ?? "Status unavailable" }
    package var epic: WatchID? { value["epic_id"].string.map { WatchID(id.project, $0) } }
    package var orchestrator: String {
        let orchestration = value["orchestration"]
        let actor = value["orchestrator"]
        if value["plan"].bool == true { return "Plan" }
        let name = actor.text("actor_display", "label", "session_id") ??
            (orchestration["state"].string == "active" ? orchestration.text("actor_display", "session_id") : nil)
        guard let name else { return "Plan" }
        return value["orchestration_connection"].string == "recovery_required" ? "\(name) · recovery required" : name
    }
}

package enum WatchTicketSurface: String, CaseIterable, Codable, Sendable {
    case current = "Current", closed = "Done / Archived", done = "Done"
    case canceled = "Canceled", archived = "Archived", trash = "Trash"

    package var wireSurface: String {
        switch self {
        case .current: "tickets"
        case .trash: "trash"
        case .closed, .done, .canceled, .archived: "archived"
        }
    }

    package var status: String? {
        switch self {
        case .done: "done"
        case .canceled: "canceled"
        case .archived: "archived"
        default: nil
        }
    }
}

package enum WatchTagMode: String, CaseIterable, Codable, Sendable {
    case any, all, none
}

package enum WatchTicketGrouping: String, CaseIterable, Codable, Sendable {
    case status, epic, none
}

package enum WatchTicketOrder: String, CaseIterable, Codable, Sendable {
    case manual, priority, updated = "updated_desc"
}

package struct WatchQuery: Codable, Equatable, Sendable {
    package var project: String?
    package var text = ""
    package var status = "all"
    package var tag = "all"
    package var tagIDs: [String] = []
    package var tagMode = WatchTagMode.any
    package var grouping = WatchTicketGrouping.status
    package var order = WatchTicketOrder.manual
    package var epic: String?
    package var triage: String?
    package var plannedAssignee: String?
    package var actualAssignee: String?
    package var surface = WatchTicketSurface.current
    package var archived: Bool {
        get { surface.wireSurface == "archived" }
        set { surface = newValue ? .closed : .current }
    }
    package var locale = Locale.current.identifier(.bcp47)

    package init(project: String? = nil, epic: String? = nil, actualAssignee: String? = nil) {
        self.project = project
        self.epic = epic
        self.actualAssignee = actualAssignee
    }

    package mutating func applyDisplayDefaults(_ project: WatchValue?) {
        let defaults = project?["default_view"]
        grouping = defaults?["group_by"].string.flatMap(WatchTicketGrouping.init(rawValue:)) ?? .status
        order = defaults?["order_by"].string.flatMap(WatchTicketOrder.init(rawValue:)) ?? .manual
    }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.opaqueID == rhs.project.opaqueID && lhs.text == rhs.text && lhs.status.opaqueID == rhs.status.opaqueID &&
            lhs.tag.opaqueID == rhs.tag.opaqueID && lhs.epic.opaqueID == rhs.epic.opaqueID &&
            lhs.triage.opaqueID == rhs.triage.opaqueID && lhs.actualAssignee.opaqueID == rhs.actualAssignee.opaqueID &&
            lhs.surface == rhs.surface && lhs.locale == rhs.locale && lhs.sameExtendedFilters(rhs) &&
            lhs.grouping == rhs.grouping && lhs.order == rhs.order
    }

    package var isUnfilteredManualCurrent: Bool {
        text.isEmpty && surface == .current && status == "all" && tag == "all" && tagIDs.isEmpty
            && epic == nil && triage == nil && plannedAssignee == nil && actualAssignee == nil
            && order == .manual
    }

    private func sameExtendedFilters(_ other: Self) -> Bool {
        plannedAssignee.opaqueID == other.plannedAssignee.opaqueID && tagMode == other.tagMode &&
            tagIDs.map(\.opaqueID) == other.tagIDs.map(\.opaqueID)
    }
}

package struct WatchTicketPage: Sendable {
    package let readID: UUID
    package let contentRevision: UUID
    package let tasks: [WatchRow]
    package let triages: [WatchRow]
    package let ordinary: [WatchRow]
    package let matched: Int64
    package let scoped: Int64
    package let next: String?
    package let loadedPages: Int
    package let facets: [String: [WatchRow]]

    package init(_ result: WatchValue, project: String?, excluding denied: Set<OpaqueID>) throws {
        let page = result["tickets_page"]
        guard result["schema_version"].integer == 1, case .array = page["tasks"],
              let matched = page["matched_count"].integer, let scoped = page["scoped_count"].integer,
              matched >= 0, scoped >= matched else { throw ClientError.invalidResponse }
        func rows(_ key: String) -> [WatchRow] {
            page[key].array.compactMap { WatchRow($0, project: project) }.filter { !denied.contains($0.id.project.opaqueID) }
        }
        tasks = rows("tasks")
        triages = rows("triages")
        let ids = Set(page["ordinary_ids"].array.compactMap { $0.string.opaqueID })
        let grouped = Self.groupedIDs(triages)
        ordinary = tasks.filter { ids.contains($0.id.id.opaqueID) && !grouped.contains($0.id) }
        facets = Dictionary(uniqueKeysWithValues: ["statuses", "tags", "epics", "filter_triages"].map { ($0, rows($0)) })
        self.matched = matched
        self.scoped = scoped
        next = page["has_more"].bool == true ? page["next_cursor"].string : nil
        loadedPages = 1
        readID = UUID()
        contentRevision = UUID()
    }

    package func appending(_ page: Self) -> Self { Self(loaded: self, continuation: page) }

    package func patching(task row: WatchRow) -> Self? {
        guard tasks.contains(where: { $0.id == row.id }) else { return nil }
        return applyingDelta(updated: [row], removed: [])
    }

    package func applyingDelta(updated: [WatchRow], removed: Set<WatchID>, scoped newScoped: Int64? = nil) -> Self {
        let replacements = Dictionary(uniqueKeysWithValues: updated.map { ($0.id, $0) })
        let nextTasks = tasks.compactMap { row -> WatchRow? in
            if removed.contains(row.id) { return nil }
            return replacements[row.id] ?? row
        }
        let nextOrdinary = ordinary.compactMap { row -> WatchRow? in
            if removed.contains(row.id) { return nil }
            return replacements[row.id] ?? row
        }
        let nextTriages = removed.isEmpty ? triages : triages.map { $0.removingMembers(removed) }
        let removedCount = Int64(max(0, tasks.count - nextTasks.count))
        let nextMatched = max(0, matched - removedCount)
        let resolvedScoped = max(nextMatched, newScoped ?? scoped)
        let update = DeltaCopy(
            readID: readID, tasks: nextTasks, triages: nextTriages,
            ordinary: nextOrdinary, matched: nextMatched, scoped: resolvedScoped
        )
        return Self(copying: self, update: update)
    }

    package func preservingIdentity(from previous: Self) -> Self {
        let sameOrder = tasks.map(\.id) == previous.tasks.map(\.id)
            && triages.map(\.id) == previous.triages.map(\.id)
            && ordinary.map(\.id) == previous.ordinary.map(\.id)
            && triages.map(\.pageMemberIDs) == previous.triages.map(\.pageMemberIDs)
            && next.opaqueID == previous.next.opaqueID
            && matched == previous.matched
        guard sameOrder else { return self }
        let update = DeltaCopy(
            readID: previous.readID, tasks: tasks, triages: triages,
            ordinary: ordinary, matched: matched, scoped: scoped
        )
        return Self(copying: self, update: update)
    }

    private struct DeltaCopy {
        let readID: UUID
        let tasks: [WatchRow]
        let triages: [WatchRow]
        let ordinary: [WatchRow]
        let matched: Int64
        let scoped: Int64
    }

    private init(copying base: Self, update: DeltaCopy) {
        readID = update.readID
        contentRevision = UUID()
        tasks = update.tasks
        triages = update.triages
        ordinary = update.ordinary
        matched = update.matched
        scoped = update.scoped
        next = base.next
        loadedPages = base.loadedPages
        facets = base.facets
    }

    private init(loaded: Self, continuation: Self) {
        readID = loaded.readID
        contentRevision = UUID()
        var seen = Set<WatchID>()
        tasks = (loaded.tasks + continuation.tasks).filter { seen.insert($0.id).inserted }
        triages = Self.mergeTriages(loaded.triages + continuation.triages)
        let grouped = Self.groupedIDs(triages)
        let ordinaryIDs = Set((loaded.ordinary + continuation.ordinary).map(\.id))
        ordinary = tasks.filter { ordinaryIDs.contains($0.id) && !grouped.contains($0.id) }
        matched = continuation.matched
        scoped = continuation.scoped
        next = continuation.next
        loadedPages = loaded.loadedPages + 1
        facets = loaded.facets
    }

    private static func mergeTriages(_ rows: [WatchRow]) -> [WatchRow] {
        var headers: [WatchRow] = []
        var positions: [WatchID: Int] = [:]
        for row in rows {
            if let position = positions[row.id] {
                headers[position] = headers[position].includingMembers(from: row)
            } else {
                positions[row.id] = headers.count
                headers.append(row)
            }
        }
        return headers
    }

    private static func groupedIDs(_ triages: [WatchRow]) -> Set<WatchID> {
        Set(triages.flatMap { row in
            row.value["page_member_ids"].array.compactMap(\.string).map { WatchID(row.id.project, $0) }
        })
    }

    package func members(in triage: WatchRow) -> [WatchRow] {
        let ids = Set(triage.pageMemberIDs)
        return tasks.filter { $0.id.project.opaqueID == triage.id.project.opaqueID && ids.contains($0.id.id.opaqueID) }
    }

    package func isGroupedMember(_ id: WatchID) -> Bool {
        triages.contains { triage in
            triage.id.project.opaqueID == id.project.opaqueID
                && triage.pageMemberIDs.contains(id.id.opaqueID)
        }
    }
}

package func fetchProjects(_ client: ChecklistClient, denied: Set<OpaqueID>) async throws -> [WatchRow] {
    let result = try await client.watchRead(["v1", "projects"], [.init(name: "include_archived", value: "true")])
    guard case .array = result["projects"] else { throw ClientError.invalidResponse }
    return result["projects"].array.compactMap {
        WatchRow($0, project: $0["id"].string)
    }.filter { !denied.contains($0.id.project.opaqueID) }
}

package func fetchTickets(_ client: ChecklistClient, query: WatchQuery, cursor: String?, generation: String?,
                  denied: Set<OpaqueID>) async throws -> (page: WatchTicketPage, reset: Bool) {
    func read(_ cursor: String?) async throws -> WatchTicketPage {
        let response = try await client.readWatchProjection(query.request(cursor: cursor, generation: generation))
        return try WatchTicketPage(response.decode(WatchValue.self), project: query.project, excluding: denied)
    }
    do { return (try await read(cursor), false) }
    catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil { return (try await read(nil), true) }
}

extension ChecklistClient {
    package func watchRead(_ path: [String], project: String? = nil, generation: String? = nil,
                   _ arguments: [URLQueryItem] = []) async throws -> WatchValue {
        try await readWatchProjection(.init(path, arguments: arguments, projectID: project, scopeGeneration: generation))
            .decode(WatchValue.self)
    }
}
