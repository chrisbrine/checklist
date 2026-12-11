import ChecklistWatchCore
import Foundation

package struct WatchStatusGroup: Identifiable, Sendable {
    package let id: String
    package let title: String
    package let category: String
    package let archived: Bool
    package var rows: [WatchRow]
}

package struct WatchStatusCount: Identifiable, Equatable, Sendable {
    package let id: String
    package let name: String
    package let category: String
    package let count: Int64
}

package func statusCategoryRank(_ category: String) -> Int {
    statusCategoryRanks[canonicalStatusCategory(category)] ?? 99
}

package func statusCountEntries(_ row: WatchRow, activeOnly: Bool = false) -> [WatchStatusCount] {
    let entries: [WatchStatusCount] = row.value["member_status_counts"].array.compactMap { entry in
        let normalized = canonicalStatusCategory(entry["category"].string ?? "unknown")
        guard !activeOnly || normalized == "active",
              let name = entry.text("name", "category"),
              let count = entry["count"].integer else { return nil }
        return WatchStatusCount(id: "\(normalized):\(name)", name: name, category: normalized, count: count)
    }
    return entries.sorted { lhs, rhs in
        let leftRank = statusCategoryRank(lhs.category)
        let rightRank = statusCategoryRank(rhs.category)
        if leftRank != rightRank { return leftRank < rightRank }
        return lhs.name.localizedStandardCompare(rhs.name) == .orderedAscending
    }
}

package func statusCounts(_ row: WatchRow, activeOnly: Bool = false) -> String {
    statusCountEntries(row, activeOnly: activeOnly)
        .map { "\($0.name) \($0.count)" }
        .joined(separator: " · ")
}

package func statusGroups(
    _ rows: [WatchRow],
    activeOnly: Bool = false,
    mergeSections: Bool = true,
    order: WatchTicketOrder? = nil
) -> [WatchStatusGroup] {
    var groups: [WatchStatusGroup] = []
    var positions: [StatusGroupKey: Int] = [:]
    for row in rows where !activeOnly || canonicalStatusCategory(row.category) == "active" {
        let key = statusGroupKey(row)
        let existing = mergeSections ? positions[key] : trailingMatch(in: groups, key: key)
        if let existing {
            groups[existing].rows.append(row)
        } else {
            let group = WatchStatusGroup(
                id: key.identifier, title: key.title, category: key.category, archived: key.archived, rows: [row]
            )
            if mergeSections { positions[key] = groups.count }
            groups.append(group)
        }
    }
    if mergeSections { groups.sort(by: statusGroupOrder) }
    guard let order else { return groups }
    return groups.map { group in
        WatchStatusGroup(
            id: group.id, title: group.title, category: group.category, archived: group.archived,
            rows: sortStatusRows(group.rows, by: order)
        )
    }
}

private let statusCategoryRanks: [String: Int] = [
    "active": 0, "review": 1, "ready": 2, "queued": 3,
    "blocked": 4, "parked": 5, "draft": 6, "done": 7, "canceled": 8,
]

private let statusCategoryAliases: [String: String] = [
    "in_progress": "active", "working": "active",
    "in_review": "review",
    "completed": "done",
    "cancelled": "canceled",
]

private let priorityRanks: [String: Int] = [
    "urgent": 0, "high": 1, "normal": 2, "low": 3,
]

private struct StatusGroupKey: Hashable {
    let archived: Bool
    let category: String
    let title: String

    var identifier: String { "\(archived ? "archived" : "live"):\(category):\(title)" }
}

private struct TicketSortEntry {
    let row: WatchRow
    let priority: Int
    let manualOrder: Int64
    let date: Date?
    let rawDate: String?
    let key: String?
    let offset: Int
}

private func canonicalStatusCategory(_ category: String) -> String {
    let lowered = category.lowercased()
    return statusCategoryAliases[lowered] ?? lowered
}

private func statusGroupKey(_ row: WatchRow) -> StatusGroupKey {
    let archived = row.value["archived"].bool == true
    let normalized = canonicalStatusCategory(row.category)
    let draft = normalized == "queued" && row.value["readiness"].string == "draft"
    let category = draft ? "draft" : normalized
    let title = statusGroupTitle(row, archived: archived, draft: draft, category: category)
    return StatusGroupKey(archived: archived, category: category, title: title)
}

private func statusGroupTitle(_ row: WatchRow, archived: Bool, draft: Bool, category: String) -> String {
    if archived { return "Archived · " + (draft ? "Draft" : row.status) }
    if draft { return "Drafts" }
    return category == "active" ? "Active" : row.status
}

private func trailingMatch(in groups: [WatchStatusGroup], key: StatusGroupKey) -> Int? {
    guard let last = groups.indices.last, groups[last].id == key.identifier else { return nil }
    return last
}

private func statusGroupOrder(_ lhs: WatchStatusGroup, _ rhs: WatchStatusGroup) -> Bool {
    if lhs.archived != rhs.archived { return !lhs.archived }
    let leftRank = statusCategoryRank(lhs.category)
    let rightRank = statusCategoryRank(rhs.category)
    if leftRank != rightRank { return leftRank < rightRank }
    return lhs.title.localizedStandardCompare(rhs.title) == .orderedAscending
}

private func sortStatusRows(_ rows: [WatchRow], by order: WatchTicketOrder) -> [WatchRow] {
    let dateField = order == .updated ? "updated_at" : "created_at"
    let entries = rows.enumerated().map { offset, row in
        let rawDate = row.value.text(dateField)
        return TicketSortEntry(
            row: row,
            priority: priorityRanks[row.value["priority"].string?.lowercased() ?? ""] ?? 4,
            manualOrder: row.value["order"].integer ?? 1,
            date: rawDate.flatMap(parseTicketTimestamp),
            rawDate: rawDate,
            key: row.value.text("key"),
            offset: offset
        )
    }
    return entries.sorted { compareEntries($0, $1, order: order) }.map(\.row)
}

private func compareEntries(_ lhs: TicketSortEntry, _ rhs: TicketSortEntry, order: WatchTicketOrder) -> Bool {
    let ordered: Bool? = switch order {
    case .updated:
        compareDates(lhs, rhs, descending: true) ?? compareKeys(lhs.key, rhs.key)
    case .priority:
        compareOrdered(lhs.priority, rhs.priority) ?? compareManual(lhs, rhs)
    case .manual:
        compareManual(lhs, rhs)
    }
    return ordered ?? (lhs.offset < rhs.offset)
}

private func compareManual(_ lhs: TicketSortEntry, _ rhs: TicketSortEntry) -> Bool? {
    compareOrdered(lhs.manualOrder, rhs.manualOrder)
        ?? compareDates(lhs, rhs, descending: false)
        ?? compareKeys(lhs.key, rhs.key)
}

private func compareDates(_ lhs: TicketSortEntry, _ rhs: TicketSortEntry, descending: Bool) -> Bool? {
    if let left = lhs.date, let right = rhs.date {
        return compareOrdered(left, right, descending: descending)
    }
    if (lhs.date != nil) != (rhs.date != nil) {
        return descending ? (lhs.date != nil) : (lhs.date == nil)
    }
    return compareOptionalText(lhs.rawDate, rhs.rawDate, descending: descending)
}

private func compareOptionalText(_ lhs: String?, _ rhs: String?, descending: Bool) -> Bool? {
    if let left = lhs, let right = rhs {
        return compareOrdered(left, right, descending: descending)
    }
    if (lhs != nil) != (rhs != nil) {
        return descending ? (lhs != nil) : (lhs == nil)
    }
    return nil
}

private func compareKeys(_ lhs: String?, _ rhs: String?) -> Bool? {
    switch (lhs, rhs) {
    case let (left?, right?):
        let result = left.localizedStandardCompare(right)
        return result == .orderedSame ? nil : (result == .orderedAscending)
    case (_?, nil): return true
    case (nil, _?): return false
    case (nil, nil): return nil
    }
}

private func compareOrdered<T: Comparable>(_ lhs: T, _ rhs: T, descending: Bool = false) -> Bool? {
    if lhs == rhs { return nil }
    return descending ? (lhs > rhs) : (lhs < rhs)
}

private func parseTicketTimestamp(_ value: String) -> Date? {
    (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(value))
        ?? (try? Date.ISO8601FormatStyle().parse(value))
}
