import ChecklistTransport
import Foundation

/// Only these seven shapes can cross the owner-web bridge. IDs in a route are
/// decoded once, while the query is checked against that particular shape.
enum MediaRead: String, CaseIterable {
    case types = "media/types", rounds = "media/rounds", header = "media/rounds/{id}"
    case items = "media/rounds/{id}/items", counts = "media/rounds/{id}/counts", item = "media/rounds/{id}/items/{id}"
    case examples = "media/rounds/{id}/items/{id}/examples"

    /// The segments after the project.
    init?(_ parts: [String]) {
        guard let kind = Self.allCases.first(where: { PageRoute($0.rawValue).matches(parts) }) else { return nil }
        self = kind
    }

    static let routes = allCases.flatMap { read in
        read.queries.map { PageRoute("projects/{project}/" + read.rawValue, query: $0) }
    }

    /// The directions and the tickets of a round continue one at a time.
    private var queries: [[String: PageRule]] {
        let list: [String: PageRule] = ["limit": .number(1...50), "cursor": .cursor]
        let states: Set<String> = ["live", "earlier", "draft", "open", "closed", "canceled", "archived"]
        return switch self {
        case .types: [list]
        case .rounds: [list.merging(["type_id": .id, "state": .words(states)]) { $1 }]
        case .header: [["directions": .cursor], ["tickets": .cursor]]
        case .items: [list.merging(["filter": .code(16_384)]) { $1 }]
        case .counts: [["filter": .code(16_384), "item_id": .id]]
        case .item: [[:]]
        case .examples: [["match": .code(16_384), "limit": .number(1...8), "cursor": .cursor]]
        }
    }

    /// A route checks the names and the shape. Only this knows what a filter may say.
    static func accepts(_ address: PageAddress) -> Bool {
        address.query["filter"].map { MediaFilter.valid($0, match: false) } != false &&
            address.query["match"].map { MediaFilter.valid($0, match: true) } != false
    }
}

private enum MediaFilter {
    private static let states = ["pending", "accepted", "changes_requested", "needs_look", "stale", "excluded"]
    private static let names: Set<String> = [
        "dispositions", "same_as", "suggestions", "has_note", "note_item_ids", "columns", "group_by", "sort",
    ]

    private static func decode(_ encoded: String, match: Bool) -> WatchValue? {
        let base = encoded.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let padded = base + String(repeating: "=", count: (4 - base.utf8.count % 4) % 4)
        guard encoded.wholeMatch(of: /[A-Za-z0-9_-]+/) != nil,
              let data = Data(base64Encoded: padded), data.count <= (match ? 2048 : 8192),
              data.base64EncodedString() == padded, (try? CanonicalJSON.encode(data)) != nil,
              let value = try? JSONDecoder().decode(WatchValue.self, from: data) else { return nil }
        return value
    }

    static func valid(_ encoded: String, match: Bool) -> Bool {
        guard let value = decode(encoded, match: match) else { return false }
        if match { return ids(value, through: 3) }
        guard case .object(let fields) = value, Set(fields.keys).isSubset(of: names) else { return false }
        return fields.allSatisfy { validField($0.key, $0.value, hasNote: value["has_note"].bool == true) }
    }

    private static func validField(_ name: String, _ value: WatchValue, hasNote: Bool) -> Bool {
        switch name {
        case "dispositions": ids(value, through: 6) && value.array.allSatisfy { states.contains($0.string ?? "") }
        case "same_as": same(value)
        case "suggestions": ["has", "none", "no_changes_requested"].contains(value.string ?? "")
        case "has_note": value.bool == true
        case "note_item_ids": ids(value, through: 200) && (value.array.isEmpty || hasNote)
        case "columns": ids(value, through: 8)
        case "group_by": ids(value, through: 2)
        default: sorts(value)
        }
    }

    private static func ids(_ value: WatchValue, through limit: Int) -> Bool {
        guard case .array(let list) = value, list.count <= limit else { return false }
        let ids = list.compactMap(\.string)
        return Set(ids.map(\.opaqueID)).count == list.count && ids.allSatisfy(NativeProjection.identifierValid)
    }

    private static func same(_ value: WatchValue) -> Bool {
        value.fields.count == 2 && NativeProjection.identifierValid(value["item_id"].string ?? "") &&
            !value["field_ids"].array.isEmpty && ids(value["field_ids"], through: 3)
    }

    private static func sorts(_ value: WatchValue) -> Bool {
        guard case .array(let list) = value, list.count <= 3 else { return false }
        var seen = Set<OpaqueID>()
        return list.allSatisfy { entry in
            guard let pair = sortKey(entry.fields) else { return false }
            return seen.insert(pair.opaqueID).inserted
        }
    }

    private static func sortKey(_ fields: [String: WatchValue]) -> String? {
        let order = fields["order"] ?? .string("ascending")
        let standard = ["ascending", "descending"].contains(order.string ?? "")
        var keys = fields
        keys["order"] = nil
        guard keys.count == 1 else { return nil }
        if let id = keys["field_id"]?.string, NativeProjection.identifierValid(id),
           standard || order.string == "declared_choice_order" { return "field:" + id }
        if let key = keys["key"]?.string, ["order", "title"].contains(key), standard { return key }
        return nil
    }
}
