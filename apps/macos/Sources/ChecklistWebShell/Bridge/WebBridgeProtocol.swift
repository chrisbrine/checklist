import Foundation

/// The closed set of requests the shared frontend's `MacHost` sends over the `checklist` message handler.
public enum BridgeKind: String, Sendable {
    case bootstrap, read, write, eventsStart, eventsStop
}

/// The four owner commands the shared frontend may submit. Every other command stays in the native app.
public enum BridgeWriteMethod: String, Sendable, CaseIterable {
    case humanRequestAnswer = "human_request_answer"
    case humanRequestSnooze = "human_request_snooze"
    case humanRequestCancel = "human_request_cancel"
    case messageSend = "message_send"
}

public enum BridgeRequestError: Error, Equatable, Sendable {
    case malformed
}

/// One owner command: exact project scope, canonical JSON arguments and the page's retained command UUID.
public struct BridgeWrite: Sendable, Equatable {
    public let method: BridgeWriteMethod
    public let projectID: String
    public let arguments: Data
    public let commandID: String
}

/// A typed bridge request decoded from the WKScriptMessage body (a JSON-compatible dictionary).
public struct BridgeRequest: Sendable, Equatable {
    public let id: String
    public let kind: BridgeKind
    public let path: String?
    public let cursor: String?
    public let stream: String?
    public let write: BridgeWrite?

    public init(message: Any) throws {
        guard let fields = message as? [String: Any], let id = fields["id"] as? String, Self.validID(id),
              let kind = (fields["kind"] as? String).flatMap(BridgeKind.init(rawValue:)) else {
            throw BridgeRequestError.malformed
        }
        self.id = id
        self.kind = kind
        path = try Self.path(fields, required: kind == .read)
        cursor = try Self.token(fields["cursor"])
        stream = try kind == .eventsStop ? Self.required(Self.token(fields["stream"])) : nil
        write = try kind == .write ? Self.write(fields) : nil
    }

    static func validID(_ value: String) -> Bool {
        (1...64).contains(value.utf8.count) && value.utf8.allSatisfy { isTokenByte($0) }
    }

    /// An ASCII letter, digit, hyphen or underscore: the bridge's token alphabet.
    static func isTokenByte(_ byte: UInt8) -> Bool {
        (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte) || byte == 45 || byte == 95
    }

    private static func required<T>(_ value: T?) throws -> T {
        guard let value else { throw BridgeRequestError.malformed }
        return value
    }

    private static func token(_ value: Any?) throws -> String? {
        guard let value, !(value is NSNull) else { return nil }
        guard let text = value as? String, (1...4096).contains(text.utf8.count), text.utf8.allSatisfy(isTokenByte) else {
            throw BridgeRequestError.malformed
        }
        return text
    }

    /// Only same-origin `/v1/` application paths, without traversal, fragments or another authority.
    private static func path(_ fields: [String: Any], required: Bool) throws -> String? {
        guard let path = fields["path"] as? String else {
            if required { throw BridgeRequestError.malformed }
            return nil
        }
        let route = path.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)[0]
        guard path.utf8.count <= 16_384, path.hasPrefix("/v1/"), !path.contains("//"), !path.contains("#"),
              !path.contains("\\"), !route.split(separator: "/").contains(where: { $0 == ".." || $0 == "." }),
              path.unicodeScalars.allSatisfy({ (0x21...0x7E).contains($0.value) }) else {
            throw BridgeRequestError.malformed
        }
        return path
    }

    private static func write(_ fields: [String: Any]) throws -> BridgeWrite {
        guard let method = (fields["method"] as? String).flatMap(BridgeWriteMethod.init(rawValue:)),
              let project = fields["project_id"] as? String, (1...256).contains(project.utf8.count),
              let command = fields["command_id"] as? String, command.isCanonicalCommandUUID,
              let args = fields["args"] as? [String: Any], JSONSerialization.isValidJSONObject(args) else {
            throw BridgeRequestError.malformed
        }
        let data = try JSONSerialization.data(withJSONObject: args, options: [.sortedKeys, .withoutEscapingSlashes])
        guard data.count <= 2 * 1024 * 1024 else { throw BridgeRequestError.malformed }
        return BridgeWrite(method: method, projectID: project, arguments: data, commandID: command)
    }
}

extension String {
    /// A lowercase, hyphenated, non-nil UUID, as the browser contract requires for `command_id`.
    var isCanonicalCommandUUID: Bool {
        guard utf8.count == 36, let uuid = UUID(uuidString: self), uuid.uuidString.lowercased() == self else { return false }
        return self != "00000000-0000-0000-0000-000000000000"
    }
}

/// One HTTP-shaped reply for the shared frontend's standard `Response`.
public struct BridgeReply: Sendable, Equatable {
    public let status: Int
    public let contentType: String?
    public let body: String?

    public init(status: Int, contentType: String? = nil, body: String? = nil) {
        self.status = status
        self.contentType = contentType
        self.body = body
    }

    public static func json(_ body: String, status: Int = 200) -> Self {
        Self(status: status, contentType: "application/json", body: body)
    }

    /// A refusal in the gateway's `{"error":{"code":…}}` form, so the page's refusal rules apply unchanged.
    public static func refusal(_ status: Int, code: String?) -> Self {
        guard let code, (1...64).contains(code.utf8.count), code.utf8.allSatisfy({ (65...90).contains($0) || $0 == 95 }) else {
            return Self(status: status)
        }
        return .json(#"{"error":{"code":"\#(code)"}}"#, status: status)
    }
}

/// One live-update frame pushed to an open `eventsStart` stream.
public struct BridgeFrame: Sendable, Equatable {
    public let type: String
    public let cursor: String?
    public let data: String?

    public init(type: String, cursor: String?, data: String? = nil) {
        self.type = type
        self.cursor = cursor
        self.data = data
    }
}
