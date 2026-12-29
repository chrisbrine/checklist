import Foundation

public struct SourcesFacetEntry: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, name: String, count: Int
    public init(id: String, name: String, count: Int) { self.id = id; self.name = name; self.count = count }
}

public struct SourcesFacet: Codable, Equatable, Hashable, Sendable {
    public var entries: [SourcesFacetEntry]
    public init(entries: [SourcesFacetEntry] = []) { self.entries = entries }
    public var isEmpty: Bool { entries.isEmpty }
}

public enum ExternalStateFilter: String, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case open, closed, updateFailed = "update_failed"
    public var label: String {
        switch self { case .open: "Open"; case .closed: "Closed"; case .updateFailed: "Update failed" }
    }
}

public enum IntegrationsJSONCodec {
    public static func makeDecoder() -> JSONDecoder {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let string = try container.decode(String.self)
            if let date = parseISO8601(string) { return date }
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Invalid ISO8601 date")
        }
        return decoder
    }

    public static func makeEncoder() -> JSONEncoder {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        encoder.dateEncodingStrategy = .iso8601
        return encoder
    }

    public static func parseISO8601(_ value: String) -> Date? {
        (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(value))
            ?? (try? Date.ISO8601FormatStyle().parse(value))
    }
}
