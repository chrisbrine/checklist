import ChecklistSharedWeb
import ChecklistTransport
import Foundation

package enum AdminFields {
    static func validName(_ name: String) -> Bool {
        (1...64).contains(name.utf8.count) &&
            name.range(of: #"\A[a-z][a-z0-9_]*\z"#, options: .regularExpression) != nil
    }

    static func validLimits(_ limits: [String: Int]) -> Bool {
        (1...32).contains(limits.count) && limits.allSatisfy { field, limit in
            validName(field) && permitted(field) && (1...32_768).contains(limit)
        }
    }

    /// A second guard against accidentally using transport fields in a display DTO.
    private static func permitted(_ name: String) -> Bool {
        let key = name.lowercased().replacingOccurrences(of: "_", with: "")
        return !["path", "filepath", "localpath", "url", "route", "method", "args", "arguments", "command",
                 "commandid", "signature", "signedurl", "credentials", "password", "authorization", "token",
                 "accesstoken", "secret", "bearer", "cookie", "admission", "pairingcode", "observedcontexttoken",
                 "transfer", "privatekey", "prototype", "proto", "constructor"].contains(key)
    }

    static func safe(_ value: Any, depth: Int = 0) -> Bool {
        guard depth <= 24 else { return false }
        if let object = value as? [String: Any] {
            return object.allSatisfy { permitted($0.key) && safe($0.value, depth: depth + 1) }
        }
        if let array = value as? [Any] { return array.allSatisfy { safe($0, depth: depth + 1) } }
        guard let text = value as? String else { return true }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return !trimmed.hasPrefix("/") && !trimmed.hasPrefix("~/") && !trimmed.hasPrefix("\\") &&
            !trimmed.lowercased().hasPrefix("file:") && !trimmed.contains(":\\") && !trimmed.contains("\0")
    }

    package static func validDraft(_ name: String, values: [String: String], in drafts: [String: [String: Int]]) -> Bool {
        guard let limits = drafts[name], limits.count == values.count else { return false }
        return values.allSatisfy { key, value in
            guard let limit = limits[key] else { return false }
            return value.utf8.count <= limit
        }
    }

    static func decode(_ encoded: String, limits: [String: Int]) throws -> [String: String] {
        let data = Data(encoded.utf8)
        guard data.count <= 65_536 else { throw PageRefusal() }
        // Reject duplicate keys and trailing commas before the typed decode.
        _ = try CanonicalJSON.encode(data)
        let fields = try JSONDecoder().decode([String: String].self, from: data)
        guard fields.count == limits.count, fields.allSatisfy({ key, value in
            guard let limit = limits[key] else { return false }
            return value.utf8.count <= limit && safe(value)
        }) else { throw PageRefusal() }
        return fields
    }
}
