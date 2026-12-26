import ChecklistTransport
import Foundation

/// Only these seven shapes can cross the owner-web bridge. IDs in a route are
/// decoded once, while the query is checked against that particular shape.
enum MediaRead {
    case types, rounds, header, items, counts, item, examples

    init?(_ parts: [String]) {
        guard parts.first == "media" else { return nil }
        if parts == ["media", "types"] { self = .types; return }
        guard parts.dropFirst().first == "rounds" else { return nil }
        switch parts.count {
        case 2: self = .rounds
        case 3: self = .header
        case 4 where parts[3] == "items": self = .items
        case 4 where parts[3] == "counts": self = .counts
        case 5 where parts[3] == "items": self = .item
        case 6 where parts[3] == "items" && parts[5] == "examples": self = .examples
        default: return nil
        }
    }

    static func isGroup(_ item: URLQueryItem) -> Bool {
        guard item.name == "filter", let text = item.value else { return false }
        return MediaFilter.decode(text, match: false)?["same_as"] != .null
    }

    private var names: Set<String> {
        switch self {
        case .types: ["limit", "cursor"]
        case .rounds: ["limit", "cursor", "type_id", "state"]
        case .header: ["directions", "tickets"]
        case .items: ["filter", "limit", "cursor"]
        case .counts: ["filter", "item_id"]
        case .item: []
        case .examples: ["match", "limit", "cursor"]
        }
    }

    func accepts(_ arguments: [URLQueryItem], raw: String?) -> Bool {
        let keys = Set(arguments.map(\.name))
        guard keys.count == arguments.count, keys.isSubset(of: names),
              self != .header || arguments.count <= 1 else { return false }
        let pairs = raw?.split(separator: "&") ?? []
        return zip(arguments, pairs).allSatisfy { argument, pair in
            guard let value = argument.value else { return false }
            if ["type_id", "item_id"].contains(argument.name) { return NativeProjection.identifierValid(value) }
            return pair == argument.name + "=" + value && valid(argument.name, value)
        }
    }

    private func valid(_ name: String, _ value: String) -> Bool {
        switch name {
        case "state": return ["live", "earlier", "draft", "open", "closed", "canceled", "archived"].contains(value)
        case "limit":
            guard let n = Int(value), String(n) == value else { return false }
            return (1...(self == .examples ? 8 : 50)).contains(n)
        case "filter": return MediaFilter.valid(value, match: false)
        case "match": return MediaFilter.valid(value, match: true)
        default: return value.utf8.count <= 4096 && value.wholeMatch(of: /[A-Za-z0-9_-]+/) != nil
        }
    }
}

private enum MediaFilter {
    private static let states = ["pending", "accepted", "changes_requested", "needs_look", "stale", "excluded"]
    private static let names: Set<String> = [
        "dispositions", "same_as", "suggestions", "has_note", "note_item_ids", "columns", "group_by", "sort",
    ]

    static func decode(_ encoded: String, match: Bool) -> WatchValue? {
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
