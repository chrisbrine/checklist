import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

enum MediaSort: String, CaseIterable, Identifiable {
    case order = "Round order", title = "Title", reverseTitle = "Title, descending"
    var id: String { rawValue }
}

enum MediaSuggestionFilter: String, CaseIterable, Codable, Identifiable {
    case any = "All suggestions", has = "Has suggestions", none = "No suggestions", noChanges = "No changes requested"
    var id: String { rawValue }
}

struct MediaListOptions: Equatable, Codable {
    private static let columnsLimit = 8

    var disposition = ""
    var columns: [String] = []
    var group = ""
    var subgroup = ""
    var sort = ""
    var showSuggestionsOnly = false
    var suggestions: MediaSuggestionFilter?
    var hasNote = false

    mutating func toggleColumn(_ id: String, shown: Bool) {
        columns.removeAll { $0 == id }
        if shown && columns.count < Self.columnsLimit { columns.append(id) }
    }

    var hasFilter: Bool { filter != .object([:]) }

    /// The same columns, groups and order with the filters of `other`.
    func filtered(like other: Self) -> Self {
        var options = self
        options.disposition = other.disposition
        options.suggestions = other.suggestions
        options.showSuggestionsOnly = other.showSuggestionsOnly
        options.hasNote = other.hasNote
        return options
    }

    func validated(fields: Set<String>) -> Self {
        var valid = self
        valid.columns = columns.filter(fields.contains)
        if !fields.contains(group) { valid.group = "" }
        if !fields.contains(subgroup) { valid.subgroup = "" }
        if MediaSort(rawValue: sort) == nil, !fields.contains(sort) { valid.sort = "" }
        return valid
    }

    func includingColumns(_ required: [String]) -> Self {
        var options = self
        options.columns = Array((required + columns.filter { !required.contains($0) }).prefix(Self.columnsLimit))
        return options
    }

    var suggestionFilter: MediaSuggestionFilter { suggestions ?? (showSuggestionsOnly ? .has : .any) }
    var filter: WatchValue { filter(noteItems: []) }

    func filter(noteItems: [String]) -> WatchValue {
        var filter: [String: WatchValue] = [:]
        if !disposition.isEmpty { filter["dispositions"] = .array([.string(disposition)]) }
        switch suggestionFilter {
        case .any: break
        case .has, .none: filter["has_agent_suggestion"] = .boolean(suggestionFilter == .has)
        case .noChanges: filter["agent_suggestion_excludes"] = .array([.string("changes_requested")])
        }
        if hasNote {
            filter["has_note"] = .boolean(true)
            if !noteItems.isEmpty { filter["note_item_ids"] = .array(noteItems.map(WatchValue.string)) }
        }
        return .object(filter)
    }

    static func hasNote(_ row: WatchValue) -> Bool {
        row["note"].string?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
    }

    static func notedItems(_ rows: [OpaqueID: WatchValue]) -> [String] {
        rows.compactMap { hasNote($0.value) ? $0.key.rawValue : nil }.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
    }

    func scopedFilter(
        api: MediaClient, round: String, drafts: MediaDecisionDraftRead?, metadata: [String: WatchValue] = [:]
    ) async throws -> WatchValue {
        let local = hasNote ? try await drafts?(api.client, .init(api.project, round)) ?? [:] : [:]
        var scoped = filter(noteItems: Self.notedItems(local)).fields
        if !metadata.isEmpty { scoped["metadata"] = .object(metadata) }
        return .object(scoped)
    }

    var list: WatchValue {
        let groups = group == subgroup ? [group] : [group, subgroup]
        return .object([
            "visible_columns": .array(columns.map(WatchValue.string)),
            "group_by": .array(groups.filter { !$0.isEmpty }.map(WatchValue.string)),
            "sort": .array([sortEntry])
        ])
    }

    private var sortEntry: WatchValue {
        switch MediaSort(rawValue: sort) {
        case .order: .object(["key": .string("order")])
        case .title: .object(["key": .string("title")])
        case .reverseTitle: .object(["key": .string("title"), "order": .string("descending")])
        case nil: sort.isEmpty ? .object(["key": .string("order")]) : .object(["field_id": .string(sort)])
        }
    }
}

@MainActor @Observable
final class MediaItemsModel {
    private(set) var rows: [MediaRow] = []
    private(set) var next: String?
    private(set) var counts: [String: WatchValue] = [:]
    private(set) var issue: String?
    private(set) var loading = false
    /// The list was read and holds nothing.
    private(set) var isEmpty = false
    @ObservationIgnored private var read = UUID()
    @ObservationIgnored private var filter: [String: WatchValue] = [:]

    /// Whether the filter of the loaded list leaves an item out. On a longer list, one count without the item tells.
    func hides(_ item: String, api: MediaClient, round: String) async -> Bool {
        guard !filter.isEmpty, !rows.contains(where: { $0.id.opaqueID == item.opaqueID }) else { return false }
        guard next != nil else { return true }
        let others = filter.merging(["hidden_item_ids": .array([.string(item)])]) { $1 }
        let counted = try? await api.query("media_item_counts", ["round_id": .string(round), "filter": .object(others)])
        return counted.map { Self.total($0["counts"].fields) == Self.total(counts) } ?? true
    }

    private static func total(_ counts: [String: WatchValue]) -> Int64 { counts.values.reduce(0) { $0 + ($1.integer ?? 0) } }

    /// Returns whether a list was loaded.
    @discardableResult
    func load(api: MediaClient, round: String, options: MediaListOptions, more: Bool, drafts: MediaDecisionDraftRead? = nil) async -> Bool {
        let cursor = more ? next : nil
        guard !more || (cursor != nil && !loading) else { return false }
        let id = UUID()
        read = id
        loading = true
        defer { if read == id { loading = false } }
        do {
            let filter = try await options.scopedFilter(api: api, round: round, drafts: drafts)
            let result = try await readPage(api: api, round: round, options: options, cursor: cursor, filter: filter)
            try Task.checkCancellation()
            guard read == id else { return false }
            try install(result, append: cursor != nil)
            self.filter = filter.fields
            issue = nil
            return true
        } catch ClientError.refused(_, "CURSOR_RESET") where more {
            if read == id { return await load(api: api, round: round, options: options, more: false, drafts: drafts) }
        } catch is CancellationError {} catch {
            guard !Task.isCancelled, read == id else { return false }
            (rows, isEmpty) = ([], false)
            counts = [:]
            next = nil
            issue = ownerIssue(error)
        }
        return false
    }

    private func readPage(
        api: MediaClient, round: String, options: MediaListOptions, cursor: String?, filter: WatchValue
    ) async throws -> MediaPage {
        var arguments: [String: WatchValue] = [
            "round_id": .string(round), "list": options.list, "filter": filter, "limit": .integer(50)
        ]
        arguments["cursor"] = cursor.map(WatchValue.string)
        return try await MediaPage(api.query("media_item_page", arguments), round: round)
    }

    private func install(_ page: MediaPage, append: Bool) throws {
        let newRows = append ? rows + page.rows : page.rows
        guard Set(newRows.map { $0.id.opaqueID }).count == newRows.count,
              !append || page.next == nil || page.next.opaqueID != next.opaqueID else { throw WatchIssue.changed }
        (rows, isEmpty) = (newRows, newRows.isEmpty)
        next = page.next
        counts = page.counts
    }
}
