import Foundation

public struct ServiceIdentity: Decodable, Hashable, Sendable {
    public let serverID: String
    public let incarnation: String
    public let authorityEpoch: String
    public let version: String
    public let capabilities: [String]
    public let transferOrigin: ServerOrigin?

    enum CodingKeys: String, CodingKey {
        case serverID = "server_id", incarnation, authorityEpoch = "authority_epoch"
        case version, capabilities, transferOrigin = "transfer_origin"
    }

    public init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        serverID = try fields.decode(String.self, forKey: .serverID)
        incarnation = try fields.decode(String.self, forKey: .incarnation)
        authorityEpoch = try (try? fields.decode(String.self, forKey: .authorityEpoch))
            ?? String(fields.decode(Int64.self, forKey: .authorityEpoch))
        version = try fields.decode(String.self, forKey: .version)
        capabilities = try fields.decode([String].self, forKey: .capabilities)
        transferOrigin = try fields.decodeIfPresent(ServerOrigin.self, forKey: .transferOrigin)
        guard serverID.isWireUUID, incarnation.isWireUUID, authorityEpoch.isGeneration else {
            throw ClientError.invalidResponse
        }
    }
}

struct OwnerCredentials: Decodable, Sendable {
    let issuer: String
    let generation: String
    let audience: String
    let access: String
    let refresh: String
    let seconds: Int

    enum CodingKeys: String, CodingKey {
        case issuer = "issuer_id", generation = "issuer_generation", audience
        case access = "access_token", refresh = "refresh_token", seconds = "expires_in"
    }

    func validate(issuer: String, generation: String) throws {
        guard audience == "owner", self.issuer == issuer, self.generation == generation,
              (1...600).contains(seconds), access.isOwnerToken("access"), refresh.isOwnerToken("refresh") else {
            throw ClientError.invalidProof
        }
    }
}

struct OwnerBinding: Codable, Sendable {
    let scope: InstallationScope
    var refresh: String?
}

public struct InstallationScope: Hashable, Codable, Sendable {
    public let origin: ServerOrigin
    public let serverID: String
    public let incarnation: String
    public let authorityEpoch: String
    public let issuer: String
    public let issuerGeneration: String

    func matches(_ service: ServiceIdentity) -> Bool {
        serverID == service.serverID && incarnation == service.incarnation && authorityEpoch == service.authorityEpoch
    }
}

extension String {
    var isGeneration: Bool { Int64(self).map { $0 > 0 && String($0) == self } ?? false }
    var isWireUUID: Bool { UUID(uuidString: self)?.uuidString.lowercased() == self }
    var isDigest: Bool { utf8.count == 64 && utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) } }
    var isOpaqueHeader: Bool { !isEmpty && utf8.count <= 4096 && utf8.allSatisfy { (33...126).contains($0) } }

    func isOwnerToken(_ kind: String) -> Bool {
        let fields = split(separator: ".", omittingEmptySubsequences: false)
        return fields.count == 4 && fields[0] == "owner" && fields[1] == kind &&
            String(fields[2]).isWireUUID && Data(base64URL: String(fields[3]), count: 32) != nil
    }
}

struct SigningChallenge: Decodable, Sendable {
    let v: Int
    let purpose: String
    let server_id: String
    let incarnation: String
    let origin: String
    let issuer_id: String
    let issuer_generation: String
    let challenge_id: String
    let challenge_nonce: String
    let expires_at: String
    let method: String
    let project_id: String?
    let command_id: String
    let payload_sha256: String
    let approval_id: String?

    private static let fieldNames: Set<String> = [
        "v", "purpose", "server_id", "incarnation", "origin", "issuer_id", "issuer_generation",
        "challenge_id", "challenge_nonce", "expires_at", "method", "project_id", "command_id", "payload_sha256",
    ]
    static let unbound = "00000000-0000-0000-0000-000000000000"

    init(from decoder: Decoder) throws {
        let f = try decoder.container(keyedBy: Field.self)
        let fields = Set(f.allKeys.map(\.stringValue))
        guard fields == Self.fieldNames || fields == Self.fieldNames.union(["approval_id"]) else {
            throw ClientError.invalidProof
        }
        v = try f.decode(Int.self, forKey: "v")
        purpose = try f.decode(String.self, forKey: "purpose")
        server_id = try f.decode(String.self, forKey: "server_id")
        incarnation = try f.decode(String.self, forKey: "incarnation")
        origin = try f.decode(String.self, forKey: "origin")
        issuer_id = try f.decode(String.self, forKey: "issuer_id")
        issuer_generation = try f.decode(String.self, forKey: "issuer_generation")
        challenge_id = try f.decode(String.self, forKey: "challenge_id")
        challenge_nonce = try f.decode(String.self, forKey: "challenge_nonce")
        expires_at = try f.decode(String.self, forKey: "expires_at")
        method = try f.decode(String.self, forKey: "method")
        project_id = try f.decodeIfPresent(String.self, forKey: "project_id")
        command_id = try f.decode(String.self, forKey: "command_id")
        payload_sha256 = try f.decode(String.self, forKey: "payload_sha256")
        approval_id = try f.decodeIfPresent(String.self, forKey: "approval_id")
    }

    private struct Field: CodingKey, ExpressibleByStringLiteral {
        let stringValue: String
        var intValue: Int? { nil }
        init(stringLiteral value: String) { stringValue = value }
        init?(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { return nil }
    }

    func message(
        at origin: ServerOrigin, service: ServiceIdentity, purpose: String, method: String,
        issuer: String? = nil, generation: String? = nil, approval: String? = nil,
        project: String? = nil, command: String? = nil, digest: String? = nil
    ) throws -> (command: String, data: Data) {
        let formatter = ISO8601DateFormatter()
        let expiry = formatter.date(from: expires_at) ?? {
            formatter.formatOptions.insert(.withFractionalSeconds)
            return formatter.date(from: expires_at)
        }()
        guard v == 1, self.origin == origin.description, server_id == service.serverID,
              incarnation == service.incarnation, self.purpose == purpose, self.method == method,
              issuer_id.isOpaqueHeader, issuer.map({ issuer_id == $0 }) != false,
              issuer_generation.isGeneration, generation.map({ issuer_generation == $0 }) != false,
              challenge_id.isWireUUID, Data(base64URL: challenge_nonce, count: 32) != nil,
              let expiry, expires_at.hasSuffix("Z"), expiry > Date(),
              expiry.timeIntervalSinceNow <= 125,
              approval_id == approval, project_id == project, command_id == (command ?? Self.unbound),
              payload_sha256.isDigest, digest.map({ payload_sha256 == $0 }) != false else {
            throw ClientError.invalidProof
        }
        let command = command ?? UUID().uuidString.lowercased()
        let fields: [String: Any] = [
            "v": v, "purpose": self.purpose, "server_id": server_id, "incarnation": incarnation,
            "origin": self.origin, "issuer_id": issuer_id, "issuer_generation": issuer_generation,
            "challenge_id": challenge_id, "challenge_nonce": challenge_nonce, "expires_at": expires_at,
            "method": self.method, "project_id": (project_id as Any?) ?? NSNull(),
            "command_id": command, "payload_sha256": payload_sha256,
        ]
        return (command, try CanonicalJSON.encode(JSONSerialization.data(withJSONObject: fields)))
    }
}
