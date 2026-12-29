import Foundation

public enum WatchValue: Codable, Equatable, Sendable {
    case object([String: WatchValue]), array([WatchValue]), string(String), integer(Int64), number(Double), boolean(Bool), null

    /// Zero-exception byte parser avoiding `JSONDecoder` `DecodingError` throw ladders.
    public static func decode(from data: Data) throws -> Self { try WatchValueParser.parse(data) }
    package static func decodeEnvelope(from data: Data) throws -> Self { try WatchValueParser.parseEnvelope(data) }
    package static func decodeDictionary(from data: Data) throws -> [OpaqueID: Self] {
        guard case .object(let fields) = try WatchValueParser.parse(data) else { throw ClientError.invalidResponse }
        var mapped: [OpaqueID: Self] = [:]; mapped.reserveCapacity(fields.count)
        for (key, value) in fields { mapped[key.opaqueID] = value }
        return mapped
    }

    public static func == (lhs: Self, rhs: Self) -> Bool {
        switch (lhs, rhs) {
        case (.object(let a), .object(let b)): a == b
        case (.array(let a), .array(let b)): a == b
        case (.string(let a), .string(let b)): a.opaqueID == b.opaqueID
        case (.integer(let a), .integer(let b)): a == b
        case (.number(let a), .number(let b)): a == b
        case (.boolean(let a), .boolean(let b)): a == b
        case (.null, .null): true
        default: false
        }
    }

    public init(from decoder: any Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() { self = .null }
        else if let item = try? value.decode(String.self) { self = .string(item) }
        else if let object = try? Self.decodeKeyed(decoder) { self = .object(object) }
        else if let item = try? value.decode(Bool.self) { self = .boolean(item) }
        else if let item = try? value.decode(Int64.self) { self = .integer(item) }
        else if let list = try? Self.decodeUnkeyed(decoder) { self = .array(list) }
        else { self = .number(try value.decode(Double.self)) }
    }

    private struct DynamicKey: CodingKey {
        let stringValue: String; var intValue: Int? { nil }
        init?(stringValue: String) { self.stringValue = stringValue }; init?(intValue: Int) { nil }
    }

    private static func decodeKeyed(_ decoder: any Decoder) throws -> [String: Self] {
        let container = try decoder.container(keyedBy: DynamicKey.self)
        var result: [String: Self] = [:]; result.reserveCapacity(container.allKeys.count)
        for key in container.allKeys { result[key.stringValue] = try container.decode(Self.self, forKey: key) }
        return result
    }

    private static func decodeUnkeyed(_ decoder: any Decoder) throws -> [Self] {
        var container = try decoder.unkeyedContainer(), items: [Self] = []
        if let count = container.count { items.reserveCapacity(count) }
        while !container.isAtEnd { items.append(try container.decode(Self.self)) }
        return items
    }

    public func encode(to encoder: any Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .object(let item): try value.encode(item)
        case .array(let item): try value.encode(item)
        case .string(let item): try value.encode(item)
        case .integer(let item): try value.encode(item)
        case .number(let item): try value.encode(item)
        case .boolean(let item): try value.encode(item)
        case .null: try value.encodeNil()
        }
    }

    public subscript(key: String) -> Self { fields[key] ?? .null }
    public var fields: [String: Self] { if case .object(let value) = self { value } else { [:] } }
    public var array: [Self] { if case .array(let value) = self { value } else { [] } }
    public var string: String? { if case .string(let value) = self { value } else { nil } }
    public var integer: Int64? { if case .integer(let value) = self { value } else { nil } }
    public var bool: Bool? { if case .boolean(let value) = self { value } else { nil } }

    public var display: String? {
        switch self {
        case .string(let value): value.isEmpty ? nil : value
        case .integer(let value): String(value)
        case .number(let value): String(value)
        case .boolean(let value): value ? "Yes" : "No"
        default: nil
        }
    }
    public func text(_ keys: String...) -> String? { keys.lazy.compactMap { self[$0].display }.first }
}

public struct WatchID: Hashable, Sendable {
    public let project: String; public let id: String
    public init(_ project: String, _ id: String) { (self.project, self.id) = (project, id) }
    public static func == (lhs: Self, rhs: Self) -> Bool { lhs.project.opaqueID == rhs.project.opaqueID && lhs.id.opaqueID == rhs.id.opaqueID }
    public func hash(into hasher: inout Hasher) { hasher.combine(project.opaqueID); hasher.combine(id.opaqueID) }
}

public enum WatchIssue: Error, Equatable {
    case denied, missing, stale, expired, unsupported, changed, failed

    public init(_ error: any Error) {
        if let issue = error as? Self { self = issue; return }
        switch error {
        case ClientError.revoked, ClientError.refused(401, _), ClientError.refused(403, _), ClientError.refused(404, "SCOPE_DENIED"): self = .denied
        case ClientError.refused(404, _), ClientError.refused(_, "OBJECT_UNAVAILABLE"): self = .missing
        case ClientError.refused(_, "READ_HOLD_EXPIRED"), ClientError.refused(_, "ATTACHMENT_READ_EXPIRED"), ClientError.refused(410, _), ClientError.transferInterrupted: self = .expired
        case ClientError.refused(412, _), ClientError.integrity: self = .changed
        case ClientError.refused(413, _), ClientError.refused(415, _): self = .unsupported
        case is CancellationError, ClientError.stale, ClientError.offline, ClientError.reset, ClientError.refused(408, _), ClientError.refused(429, _), ClientError.refused(500...599, _), ClientError.refused(_, "CURSOR_RESET"): self = .stale
        default: self = .failed
        }
    }

    public var title: String {
        switch self {
        case .denied: "Access denied"
        case .missing: "Record or file missing"
        case .stale: "Information may be out of date"
        case .expired: "File access expired"
        case .unsupported: "This file or representation cannot be previewed"
        case .changed: "The selected evidence changed"
        case .failed: "Could not read this information. Try again."
        }
    }
}
