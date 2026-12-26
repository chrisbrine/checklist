import Foundation

/// The closed set of browser reads the Mac shell forwards to the native owner-authenticated browser projections.
///
/// The native server serves every browser read under `/v1/owner/web` with the same engine and `checklist-wire`
/// DTOs as the browser gateway, so the shell reshapes nothing. It validates the page's raw path before any
/// percent-decoding: a project segment or `project_id` value must already be the canonical `p1_<lowercase hex>`
/// selector, so an escaped spelling of a selector or a raw project ID never reaches the server.
enum NativeProjection {
    /// One forwarded read: the native path, decoded query items and whether the reply is plain message text.
    struct Route: Equatable {
        let path: [String]
        let arguments: [URLQueryItem]
        let plainText: Bool
    }

    private static let prefix = "p1_"
    private static let maxIdentifierBytes = 512
    private static let ownerWeb = ["v1", "owner", "web", "v1"]
    private static let globals: Set<[String]> = [["projects"], ["workspace", "bootstrap"], ["tickets"], ["workspace"],
                                                 ["agents"], ["agents", "roster"]]
    private static let projectSurfaces: Set<String> = ["tickets", "triages", "epics", "policy", "taxonomy", "history"]
    private static let ticketSections: Set<String> = ["attempts", "review", "relations", "attachments"]
    private static let objectBytes = Set("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_~!$&'()+,;=:@.-%".utf8)

    /// The native route for one raw page path (`/v1/...` with an optional raw query).
    static func route(_ path: String) throws -> Route {
        let parts = path.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
        return try route(rawPath: parts[0], rawQuery: parts.count > 1 ? parts[1] : nil)
    }

    /// Unknown routes, non-canonical project selectors and malformed object segments are 404; malformed
    /// query text is 400.
    static func route(rawPath: String, rawQuery: String?) throws -> Route {
        try validateAddress(rawPath, rawQuery)
        guard rawPath.hasPrefix("/v1/"), !rawPath.contains("#") else { throw notFound }
        let raw = rawPath.dropFirst(4).split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        guard !raw.contains(where: { $0.isEmpty || $0 == "." || $0 == ".." || $0.lowercased().contains("%2f") }),
              let segments = try recognize(raw) else { throw notFound }
        let arguments = try query(rawQuery)
        if let media = MediaRead(Array(segments.dropFirst(2))), !media.accepts(arguments, raw: rawQuery) { throw invalid }
        let plainText = arguments.contains { $0.name == "message_id" }
        return Route(path: ownerWeb + segments, arguments: arguments, plainText: plainText)
    }

    private static func validateAddress(_ rawPath: String, _ rawQuery: String?) throws {
        guard !hasControl(rawPath) else { throw notFound }
        let address = rawPath + (rawQuery.map { "?" + $0 } ?? "")
        guard address.utf8.count <= 16_384, address.utf8.allSatisfy({ (32...126).contains($0) }) else { throw invalid }
    }

    /// The raw project ID a canonical selector names, or nil for any other text.
    static func projectID(selector: String) -> String? {
        guard selector.hasPrefix(prefix) else { return nil }
        let hex = Array(selector.utf8.dropFirst(prefix.utf8.count))
        guard !hex.isEmpty, hex.count <= maxIdentifierBytes * 2, hex.count.isMultiple(of: 2) else { return nil }
        var bytes: [UInt8] = []
        bytes.reserveCapacity(hex.count / 2)
        for index in stride(from: 0, to: hex.count, by: 2) {
            guard let high = nibble(hex[index]), let low = nibble(hex[index + 1]) else { return nil }
            bytes.append(high << 4 | low)
        }
        guard let id = String(bytes: bytes, encoding: .utf8), identifierValid(id) else { return nil }
        return id
    }

    private static var notFound: BridgeHTTPFailure { BridgeHTTPFailure(status: 404, code: nil) }
    private static var invalid: BridgeHTTPFailure { BridgeHTTPFailure(status: 400, code: "INVALID_INPUT") }

    /// Native segments after `/v1/`: selectors stay exactly as sent and object IDs are decoded once.
    private static func recognize(_ raw: [String]) throws -> [String]? {
        if globals.contains(raw) { return raw }
        if raw.count == 3, raw[0] == "agents", raw[2] == "received" {
            return try ["agents", object(raw[1]), "received"]
        }
        guard raw.count >= 2, raw[0] == "projects", projectID(selector: raw[1]) != nil else { return nil }
        guard let rest = try projectRoute(Array(raw.dropFirst(2))) else { return nil }
        return Array(raw.prefix(2)) + rest
    }

    private static func projectRoute(_ rest: [String]) throws -> [String]? {
        if MediaRead(rest) != nil { return try rest.map(object) }
        switch rest.count {
        case 0: return rest
        case 1: return projectSurfaces.contains(rest[0]) ? rest : nil
        case 2 where ["requests", "tickets"].contains(rest[0]): return try [rest[0], object(rest[1])]
        case 3 where rest[0] == "tickets" && ticketSections.contains(rest[2]): return try ["tickets", object(rest[1]), rest[2]]
        default: return nil
        }
    }

    /// A ticket, request or session segment, decoded once under the browser gateway's path-ID rule: only `%20`
    /// and uppercase escapes of non-ASCII bytes, never an escaped separator or dot segment.
    static func object(_ raw: String) throws -> String {
        guard raw.utf8.allSatisfy(objectBytes.contains) else { throw notFound }
        let escapes = Array(raw.utf8).split(separator: UInt8(ascii: "%"), omittingEmptySubsequences: false).dropFirst()
        guard escapes.allSatisfy(allowedEscape), let decoded = raw.removingPercentEncoding,
              decoded != ".", decoded != "..", identifierValid(decoded) else { throw notFound }
        return decoded
    }

    private static func allowedEscape(_ rest: ArraySlice<UInt8>) -> Bool {
        let hex = Array(rest.prefix(2))
        guard hex.count == 2 else { return false }
        if hex == Array("20".utf8) { return true }
        return Array("89ABCDEF".utf8).contains(hex[0]) && Array("0123456789ABCDEF".utf8).contains(hex[1])
    }

    /// Query items decoded once with form rules. `project_id` must be the canonical selector before decoding.
    private static func query(_ raw: String?) throws -> [URLQueryItem] {
        guard let raw else { return [] }
        guard !raw.isEmpty, !raw.contains("#"), !hasControl(raw) else { throw invalid }
        return try raw.split(separator: "&", omittingEmptySubsequences: false).map { try queryItem(String($0)) }
    }

    /// One `key=value` pair. Form-encoded `+` becomes a space and `%2B` decodes to a literal `+`, which
    /// `ChecklistTransport` percent-encodes back as `%2B` on the native request.
    private static func queryItem(_ pair: String) throws -> URLQueryItem {
        let fields = pair.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
        guard fields.count == 2, !fields[0].isEmpty, fields[0].utf8.allSatisfy(isKeyByte) else { throw invalid }
        if fields[0] == "project_id" {
            guard projectID(selector: fields[1]) != nil else { throw invalid }
            return URLQueryItem(name: "project_id", value: fields[1])
        }
        guard let value = fields[1].replacingOccurrences(of: "+", with: " ").removingPercentEncoding,
              !hasControl(value) else { throw invalid }
        return URLQueryItem(name: fields[0], value: value)
    }

    private static func isKeyByte(_ byte: UInt8) -> Bool { (97...122).contains(byte) || byte == 95 }

    private static func hasControl(_ text: String) -> Bool {
        text.unicodeScalars.contains { $0.properties.generalCategory == .control }
    }

    static func identifierValid(_ id: String) -> Bool {
        !id.isEmpty && id.utf8.count <= maxIdentifierBytes && !hasControl(id)
    }

    private static func nibble(_ byte: UInt8) -> UInt8? {
        switch byte {
        case 48...57: byte - 48
        case 97...102: byte - 87
        default: nil
        }
    }
}
