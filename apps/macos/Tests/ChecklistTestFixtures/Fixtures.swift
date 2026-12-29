import CryptoKit
import Foundation
@testable import ChecklistTransport

public enum ActivityFrame {
    private static let resetReason = "scope_or_window_changed"
    public static let heartbeat = ": heartbeat\n\n"
    public static let reset = "event: reset\ndata: {\"reason\":\"\(resetReason)\"}\n\n"

    public static func refuseCursor(_ reply: LoopbackHTTPS.Reply) {
        reply.json(409, ["error": ["code": "CURSOR_RESET", "details": ["reason": resetReason]]])
    }

    public static func ready(_ cursor: String) -> String { frame("ready", cursor: cursor, data: "{}") }
    public static func checkpoint(_ cursor: String) -> String { frame("checkpoint", cursor: cursor, data: "{}") }

    public struct Entity: Sendable {
        public var id: String?
        public var kind: String?
        public var revision: Int64?

        public init(id: String? = "t", kind: String? = "ticket", revision: Int64? = 1) {
            self.id = id
            self.kind = kind
            self.revision = revision
        }
    }

    public static func change(
        _ id: String, cursor: String, project: String?, entity: Entity? = .init(), kind: String = "updated"
    ) -> String {
        changeEvent(id: id, cursor: cursor, project: project, entity: entity,
                    detail: (kind: kind, occurredAt: "2026-12-02T17:00:00.000001+00:00"))
    }

    public static func change(
        _ id: String, cursor: String, project: String?, kind: String, occurredAt: String?
    ) -> String {
        changeEvent(id: id, cursor: cursor, project: project, entity: nil, detail: (kind: kind, occurredAt: occurredAt))
    }

    private static func changeEvent(
        id: String, cursor: String, project: String?, entity: Entity?, detail: (kind: String, occurredAt: String?)
    ) -> String {
        let fields: [String: Any] = [
            "event_id": id, "project_id": project as Any? ?? NSNull(), "entity_id": entity?.id as Any? ?? NSNull(),
            "entity_kind": entity?.kind as Any? ?? NSNull(), "revision": entity?.revision as Any? ?? NSNull(),
            "kind": detail.kind, "occurred_at": detail.occurredAt as Any? ?? NSNull(),
        ]
        let data = try! JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys])
        return frame("change", cursor: cursor, data: String(decoding: data, as: UTF8.self))
    }

    private static func frame(_ name: String, cursor: String, data: String) -> String {
        "event: \(name)\nid: \(cursor)\ndata: \(data)\n\n"
    }
}

package final class MemoryVault: PrivateStorage, @unchecked Sendable {
    private let lock = NSLock()
    private var items: [String: Data] = [:]

    package init() {}

    package func readAllJournals() -> [Data] { lock.withLock { items.filter { $0.key.hasPrefix("journal:") }.map(\.value) } }

    package func read(_ account: String) throws -> Data? { lock.withLock { items[account] } }
    package func update(_ account: String, _ replace: (Data?) throws -> Data?) throws {
        try lock.withLock { items[account] = try replace(items[account]) }
    }
}

package final class SoftwareDevice: DeviceSigning, @unchecked Sendable {
    private let lock = NSLock()
    private let key = P256.Signing.PrivateKey()
    private var permits = 0
    private var attempts = 0
    private var signatures = 0
    private var tamper = false
    private var preflightPasses = 0
    private var screenLocked = false

    package init() {}

    package var fingerprint: String { key.publicKey.x963Representation.sha256 }
    package var signAttempts: Int { lock.withLock { attempts } }
    package var signaturesProduced: Int { lock.withLock { signatures } }

    package func permit(_ count: Int = 1) { lock.withLock { permits += count } }
    package func setScreenLocked(_ locked: Bool) { lock.withLock { screenLocked = locked } }
    package func passNextPreflightWhileLocked(_ count: Int = 2) { lock.withLock { preflightPasses = count } }
    package func corruptSignature() { lock.withLock { tamper = true } }
    package func restoreSignature() { lock.withLock { tamper = false } }
    package func publicKey(in installation: OwnerInstallation) throws -> Data { key.publicKey.x963Representation }

    package func checkSigning(in installation: OwnerInstallation) throws {
        try lock.withLock {
            if permits > 0 { return }
            if preflightPasses > 0 { preflightPasses -= 1; return }
            throw screenLocked ? ClientError.signingLocked : ClientError.signingUnavailable
        }
    }

    package func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner {
        try lock.withLock {
            guard permits > 0 else { throw screenLocked ? ClientError.signingLocked : ClientError.signingUnavailable }
            permits -= 1
        }
        return { message in
            try self.lock.withLock {
                self.attempts += 1
                if self.tamper { return Data(repeating: 0, count: 64) }
                let signature = try self.key.signature(for: message).rawRepresentation
                self.signatures += 1
                return signature
            }
        }
    }
}

public final class ScriptedService: @unchecked Sendable {
    public typealias Extra = @Sendable (LoopbackHTTPS.Request, LoopbackHTTPS.Reply) -> Bool
    public let origin: ServerOrigin
    public let approval = UUID().uuidString.lowercased()
    public let serverID: String
    public let incarnation = UUID().uuidString.lowercased()
    public let issuer: String
    public let code = ScriptedService.randomSecret()
    private let access = "owner.access.\(UUID().uuidString.lowercased()).\(ScriptedService.randomSecret())"
    private var refresh = "owner.refresh.\(UUID().uuidString.lowercased()).\(ScriptedService.randomSecret())"
    private let fingerprint: String
    private let lock = NSLock()
    private var pairChallenge: [String: Any]?
    private var refreshChallenge: [String: Any]?
    private var commandChallenges: [String: [String: Any]] = [:]
    private var key: P256.Signing.PublicKey?
    private var wrongProofOrigin = false
    private var rotations = 0
    private var dropRefreshReply = false

    public var refreshCount: Int { lock.withLock { rotations } }

    public init(origin: ServerOrigin, fingerprint: String, serverID: String = UUID().uuidString.lowercased(),
                issuer: String = "mock-owner") {
        self.serverID = serverID
        self.origin = origin
        self.fingerprint = fingerprint
        self.issuer = issuer
    }

    public func registerImportedKey(_ point: Data) throws {
        let imported = try P256.Signing.PublicKey(x963Representation: point)
        lock.withLock { key = imported }
    }

    public func advertiseWrongPairOrigin() { lock.withLock { wrongProofOrigin = true } }
    public func loseNextRefresh() { lock.withLock { dropRefreshReply = true } }

    public func install(on mock: LoopbackHTTPS, extra: @escaping Extra = { _, _ in false }) {
        mock.route { request, reply in
            if !extra(request, reply) { self.lock.withLock { self.handle(request, reply: reply) } }
        }
    }

    private func handle(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) {
        let fields = request.fields
        let transfer = origin.description == ServerOrigin.prefilled ? ServerOrigin.defaultTransfer : origin.description
        let acceptsOwner = request.headers["authorization"] == "Bearer \(access)"
        switch (request.method, request.path) {
        case ("GET", "/v1/service"):
            reply.json(["data": [
                "server_id": serverID, "incarnation": incarnation, "authority_epoch": 1, "version": "mock-5c",
                "capabilities": ["owner_pairing", "events"], "transfer_origin": transfer,
            ]])
        case ("GET", "/v1/workspace/bootstrap") where acceptsOwner:
            reply.json(["data": ["projects": []], "event_cursor": "boot"], headers: ["Cache-Control": "no-store"])
        case ("GET", "/v1/events") where acceptsOwner:
            reply.stream()
            reply.write(ActivityFrame.ready("ready"))
        case ("POST", "/v1/auth/owner/pair/challenge"):
            handlePairChallenge(fields, reply: reply)
        case ("POST", "/v1/auth/owner/pair/finish"):
            guard pairFieldsValid(fields), let pairChallenge, let key, verify(fields, challenge: pairChallenge, key: key)
            else { deny(reply); return }
            self.pairChallenge = nil
            credentials(reply)
        default:
            handleAuthentication(request, acceptsOwner: acceptsOwner, reply: reply)
        }
    }

    private func handlePairChallenge(_ fields: [String: Any], reply: LoopbackHTTPS.Reply) {
        guard pairFieldsValid(fields) else { deny(reply); return }
        var challenge = challenge(purpose: "owner_pair", method: "POST /v1/auth/owner/pair/finish")
        if wrongProofOrigin { challenge["origin"] = "https://other.invalid" }
        pairChallenge = challenge
        challenge["approval_id"] = approval
        reply.json(["data": challenge], headers: ["Cache-Control": "no-store"])
    }

    private func handleAuthentication(_ request: LoopbackHTTPS.Request, acceptsOwner: Bool, reply: LoopbackHTTPS.Reply) {
        let fields = request.fields
        switch (request.method, request.path) {
        case ("POST", "/v1/auth/owner/challenges") where acceptsOwner:
            handleOwnerChallenge(fields, reply: reply)
        case ("POST", "/v1/auth/token/challenge"):
            guard request.headers["authorization"] == "Bearer \(refresh)" else { deny(reply, status: 401); return }
            let challenge = challenge(purpose: "token_refresh", method: "POST /v1/auth/token/refresh")
            refreshChallenge = challenge
            reply.json(["data": challenge], headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/auth/token/refresh"):
            handleRefreshFinish(request, fields: fields, reply: reply)
        case ("POST", "/v1/auth/owner/reauth/challenge"):
            guard fields["issuer_id"] as? String == issuer else { deny(reply); return }
            let challenge = challenge(purpose: "owner_reauth", method: "POST /v1/auth/owner/reauth/finish")
            refreshChallenge = challenge
            reply.json(["data": challenge], headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/auth/owner/reauth/finish"):
            guard let refreshChallenge, let key, fields["issuer_id"] as? String == issuer,
                  verify(fields, challenge: refreshChallenge, key: key) else { deny(reply); return }
            self.refreshChallenge = nil
            refresh = "owner.refresh.\(UUID().uuidString.lowercased()).\(Self.randomSecret())"
            credentials(reply)
        default:
            reply.json(404, ["error": ["code": "NOT_FOUND"]])
        }
    }

    private func handleOwnerChallenge(_ fields: [String: Any], reply: LoopbackHTTPS.Reply) {
        guard let method = fields["method"] as? String, let command = fields["command_id"] as? String,
              let digest = fields["payload_sha256"] as? String else { deny(reply); return }
        var challenge = challenge(purpose: "owner_command", method: method)
        challenge["command_id"] = command
        challenge["payload_sha256"] = digest
        challenge["project_id"] = fields["project_id"] ?? NSNull()
        commandChallenges[command] = challenge
        reply.json(["data": challenge], headers: ["Cache-Control": "no-store"])
    }

    private func handleRefreshFinish(_ request: LoopbackHTTPS.Request, fields: [String: Any], reply: LoopbackHTTPS.Reply) {
        guard request.headers["authorization"] == "Bearer \(refresh)", let refreshChallenge, let key,
              verify(fields, challenge: refreshChallenge, key: key) else { deny(reply); return }
        self.refreshChallenge = nil
        rotations += 1
        refresh = "owner.refresh.\(UUID().uuidString.lowercased()).\(Self.randomSecret())"
        if dropRefreshReply { dropRefreshReply = false; reply.drop() } else { credentials(reply) }
    }

    public func verifiesCommand(_ request: LoopbackHTTPS.Request, projectIDInBody: Bool = false, commandIDInBody: Bool = false,
                                normalizedArguments: [String: Any]? = nil) -> Bool {
        lock.withLock {
            guard let key, let command = request.headers["checklist-command-id"],
                  let challenge = commandChallenges[command], request.headers["checklist-device-id"] == issuer,
                  request.headers["authorization"] == "Bearer \(access)",
                  let digest = challenge["payload_sha256"] as? String else { return false }
            var args = request.fields
            if commandIDInBody {
                guard args.removeValue(forKey: "command_id") as? String == challenge["command_id"] as? String else { return false }
            }
            if projectIDInBody {
                guard let project = args.removeValue(forKey: "project_id") as? String,
                      let scope = challenge["project_id"] as? String, project.utf8.elementsEqual(scope.utf8) else {
                    return false
                }
            }
            let logical: [String: Any] = ["method": challenge["method"]!, "project_id": challenge["project_id"]!,
                                         "args": normalizedArguments ?? args]
            guard let body = try? JSONSerialization.data(withJSONObject: logical, options: [.sortedKeys, .withoutEscapingSlashes]),
                  body.sha256 == digest else { return false }
            commandChallenges[command] = nil
            return verify([
                "signature": request.headers["checklist-signature"] ?? "",
                "challenge_id": request.headers["checklist-challenge-id"] ?? "",
                "command_id": command,
            ], challenge: challenge, key: key)
        }
    }

    private func pairFieldsValid(_ fields: [String: Any]) -> Bool {
        guard fields["approval_id"] as? String == approval, fields["code"] as? String == code,
              let wire = fields["public_key"] as? String, let raw = Data(base64URL: wire, count: 65),
              raw.sha256 == fingerprint, let supplied = try? P256.Signing.PublicKey(x963Representation: raw) else {
            return false
        }
        key = supplied
        return true
    }

    private func verify(_ fields: [String: Any], challenge: [String: Any], key: P256.Signing.PublicKey) -> Bool {
        guard fields["challenge_id"] as? String == challenge["challenge_id"] as? String,
              let command = fields["command_id"] as? String, command.isWireUUID,
              command != "00000000-0000-0000-0000-000000000000",
              let wire = fields["signature"] as? String, let raw = Data(base64URL: wire, count: 64),
              let signature = try? P256.Signing.ECDSASignature(rawRepresentation: raw) else { return false }
        var envelope = challenge
        envelope["command_id"] = command
        guard let bytes = try? JSONSerialization.data(withJSONObject: envelope, options: [.sortedKeys, .withoutEscapingSlashes]) else {
            return false
        }
        return key.isValidSignature(signature, for: bytes)
    }

    private func challenge(purpose: String, method: String) -> [String: Any] {
        [
            "v": 1, "purpose": purpose, "server_id": serverID, "incarnation": incarnation, "origin": origin.description,
            "issuer_id": issuer, "issuer_generation": "1", "challenge_id": UUID().uuidString.lowercased(),
            "challenge_nonce": Self.randomSecret(), "expires_at": ISO8601DateFormatter().string(from: Date().addingTimeInterval(110)),
            "method": method, "project_id": NSNull(), "command_id": "00000000-0000-0000-0000-000000000000",
            "payload_sha256": Data("mock approved binding".utf8).sha256,
        ]
    }

    private func credentials(_ reply: LoopbackHTTPS.Reply) {
        reply.json(["data": [
            "issuer_id": issuer, "issuer_generation": "1", "audience": "owner", "access_token": access,
            "refresh_token": refresh, "expires_in": 600,
        ]], headers: ["Cache-Control": "no-store"])
    }

    private func deny(_ reply: LoopbackHTTPS.Reply, status: Int = 403) {
        reply.json(status, ["error": ["code": "FORBIDDEN"]], headers: ["Cache-Control": "no-store"])
    }

    public static func randomSecret() -> String {
        Data((0..<32).map { _ in UInt8.random(in: .min ... .max) }).base64URL
    }
}

public final class Record<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var items: [T] = []

    public init() {}

    public var values: [T] { lock.withLock { items } }

    @discardableResult public func add(_ value: T) -> Int {
        lock.withLock { items.append(value); return items.count }
    }
}
