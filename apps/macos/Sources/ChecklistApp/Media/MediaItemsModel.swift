import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

enum MediaSort: String, CaseIterable, Identifiable {
    case order = "Round order", title = "Title", reverseTitle = "Title, descending"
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
    var hasNote = false

    mutating func toggleColumn(_ id: String, shown: Bool) {
        columns.removeAll { $0 == id }
        if shown && columns.count < Self.columnsLimit { columns.append(id) }
    }

    func validated(fields: Set<String>) -> Self {
        var valid = self
        valid.columns = columns.filter(fields.contains)
        if !fields.contains(group) { valid.group = "" }
        if !fields.contains(subgroup) { valid.subgroup = "" }
        if MediaSort(rawValue: sort) == nil, !fields.contains(sort) { valid.sort = "" }
        return valid
    }

    var filter: WatchValue {
        var filter: [String: WatchValue] = [:]
        if !disposition.isEmpty { filter["dispositions"] = .array([.string(disposition)]) }
        if showSuggestionsOnly { filter["has_agent_suggestion"] = .boolean(true) }
        if hasNote { filter["has_note"] = .boolean(true) }
        return .object(filter)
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
    @ObservationIgnored private var read = UUID()

    func load(api: MediaClient, round: String, options: MediaListOptions, more: Bool) async {
        let cursor = more ? next : nil
        guard !more || (cursor != nil && !loading) else { return }
        let id = UUID()
        read = id
        loading = true
        defer { if read == id { loading = false } }
        do {
            let result = try await readPage(api: api, round: round, options: options, cursor: cursor)
            try Task.checkCancellation()
            guard read == id else { return }
            try install(result, append: cursor != nil)
            issue = nil
        } catch ClientError.refused(_, "CURSOR_RESET") where more {
            if read == id { await load(api: api, round: round, options: options, more: false) }
        } catch is CancellationError {} catch {
            guard !Task.isCancelled, read == id else { return }
            rows = []
            counts = [:]
            next = nil
            issue = ownerIssue(error)
        }
    }

    private func readPage(api: MediaClient, round: String, options: MediaListOptions, cursor: String?) async throws -> MediaPage {
        var arguments: [String: WatchValue] = [
            "round_id": .string(round), "list": options.list, "filter": options.filter, "limit": .integer(50)
        ]
        arguments["cursor"] = cursor.map(WatchValue.string)
        return try await MediaPage(api.query("media_item_page", arguments), round: round)
    }

    private func install(_ page: MediaPage, append: Bool) throws {
        let newRows = append ? rows + page.rows : page.rows
        guard Set(newRows.map { $0.id.opaqueID }).count == newRows.count,
              !append || page.next == nil || page.next.opaqueID != next.opaqueID else { throw WatchIssue.changed }
        rows = newRows
        next = page.next
        counts = page.counts
    }
}
