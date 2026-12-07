import ChecklistOwner
import ChecklistTransport
import Foundation

enum MediaQueryWire {
    static func arguments(for method: String, fields: [String: WatchValue]) throws -> [URLQueryItem] {
        var scalars = fields
        let filter = try compound(for: method, removingFrom: &scalars)
        var result = try scalars.sorted(by: { $0.key < $1.key }).map { key, value in
            URLQueryItem(name: key, value: try scalar(value))
        }
        if !filter.isEmpty {
            let canonical = try CanonicalJSON.encode(JSONEncoder().encode(filter))
            let encoded = canonical.base64EncodedString().replacingOccurrences(of: "+", with: "-")
                .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
            result.append(.init(name: "filter", value: encoded))
        }
        return result
    }

    private static func compound(
        for method: String, removingFrom fields: inout [String: WatchValue]
    ) throws -> [String: WatchValue] {
        switch method {
        case "media_item_page", "media_item_counts":
            let filter = fields.removeValue(forKey: "filter") ?? .object([:])
            guard case .object(var body) = filter, body["list"] == nil else { throw ClientError.invalidRequest }
            body["list"] = fields.removeValue(forKey: "list")
            return body
        case "media_approved_examples": return take(["examples"], from: &fields)
        case "media_rework_preview": return take(["items"], from: &fields)
        case "media_bulk_selection": return take(["list", "filter", "item_ids"], from: &fields)
        default: return [:]
        }
    }

    private static func take(_ keys: [String], from fields: inout [String: WatchValue]) -> [String: WatchValue] {
        var result: [String: WatchValue] = [:]
        for key in keys { result[key] = fields.removeValue(forKey: key) }
        return result
    }

    private static func scalar(_ value: WatchValue) throws -> String {
        switch value {
        case .string(let string): string
        case .integer(let number): String(number)
        case .boolean(let flag): String(flag)
        default: throw ClientError.invalidRequest
        }
    }
}
