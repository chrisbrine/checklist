import CryptoKit
import Foundation
import Security
@testable import ChecklistTransport

enum ActivityFrame {
    private static let resetReason = "scope_or_window_changed"
    static let heartbeat = ": heartbeat\n\n"
    static let reset = "event: reset\ndata: {\"reason\":\"\(resetReason)\"}\n\n"

    static func refuseCursor(_ reply: LoopbackHTTPS.Reply) {
        reply.json(409, ["error": ["code": "CURSOR_RESET", "details": ["reason": resetReason]]])
    }

    static func ready(_ cursor: String) -> String { frame("ready", cursor: cursor, data: "{}") }
    static func checkpoint(_ cursor: String) -> String { frame("checkpoint", cursor: cursor, data: "{}") }

    struct Entity {
        var id: String? = "t"
        var kind: String? = "ticket"
        var revision: Int64? = 1
    }

    static func change(
        _ id: String, cursor: String, project: String?, entity: Entity? = .init(), kind: String = "updated", occurredAt: String? = "2026-12-02T17:00:00.000001+00:00"
    ) -> String {
        let fields: [String: Any] = [
            "event_id": id, "project_id": project as Any? ?? NSNull(), "entity_id": entity?.id as Any? ?? NSNull(),
            "entity_kind": entity?.kind as Any? ?? NSNull(), "revision": entity?.revision as Any? ?? NSNull(),
            "kind": kind, "occurred_at": occurredAt as Any? ?? NSNull(),
        ]
        let data = try! JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys])
        return frame("change", cursor: cursor, data: String(decoding: data, as: UTF8.self))
    }

    private static func frame(_ name: String, cursor: String, data: String) -> String {
        "event: \(name)\nid: \(cursor)\ndata: \(data)\n\n"
    }
}

final class MemoryVault: PrivateStorage, @unchecked Sendable {
    private let lock = NSLock()
    private var items: [String: Data] = [:]

    func readAllJournals() -> [Data] { lock.withLock { items.filter { $0.key.hasPrefix("journal:") }.map(\.value) } }

    func read(_ account: String) throws -> Data? { lock.withLock { items[account] } }
    func write(_ data: Data, to account: String) throws { lock.withLock { items[account] = data } }
}

final class SoftwareDevice: DeviceSigning, @unchecked Sendable {
    private let lock = NSLock()
    private let key = P256.Signing.PrivateKey()
    private var permits = 0
    private var attempts = 0
    private var signatures = 0
    private var tamper = false

    var fingerprint: String { key.publicKey.x963Representation.sha256 }
    var signAttempts: Int { lock.withLock { attempts } }
    var signaturesProduced: Int { lock.withLock { signatures } }

    func permit(_ count: Int = 1) { lock.withLock { permits += count } }
    func corruptSignature() { lock.withLock { tamper = true } }
    func restoreSignature() { lock.withLock { tamper = false } }
    func publicKey(in account: String) throws -> Data { key.publicKey.x963Representation }

    func authorizeSigning(in account: String, reason: String) async throws -> sending DeviceSigner {
        try lock.withLock {
            guard permits > 0 else { throw ClientError.presenceRequired }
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

final class ScriptedService: @unchecked Sendable {
    typealias Extra = @Sendable (LoopbackHTTPS.Request, LoopbackHTTPS.Reply) -> Bool
    let origin: ServerOrigin
    let approval = UUID().uuidString.lowercased()
    let serverID: String
    let incarnation = UUID().uuidString.lowercased()
    let issuer = "mock-owner"
    let code = ScriptedService.randomSecret()
    private let access = "owner.access.\(UUID().uuidString.lowercased()).\(ScriptedService.randomSecret())"
    private var refresh = "owner.refresh.\(UUID().uuidString.lowercased()).\(ScriptedService.randomSecret())"
    private let fingerprint: String
    private let lock = NSLock()
    private var pairChallenge: [String: Any]?
    private var refreshChallenge: [String: Any]?
    private var commandChallenge: [String: Any]?
    private var key: P256.Signing.PublicKey?
    private var wrongProofOrigin = false
    private var rotations = 0
    private var dropRefreshReply = false

    var refreshCount: Int { lock.withLock { rotations } }

    init(origin: ServerOrigin, fingerprint: String, serverID: String = UUID().uuidString.lowercased()) {
        self.serverID = serverID
        self.origin = origin
        self.fingerprint = fingerprint
    }

    func advertiseWrongPairOrigin() { lock.withLock { wrongProofOrigin = true } }
    func loseNextRefresh() { lock.withLock { dropRefreshReply = true } }

    func install(on mock: LoopbackHTTPS, extra: @escaping Extra = { _, _ in false }) {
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
            guard pairFieldsValid(fields) else { deny(reply); return }
            var challenge = challenge(purpose: "owner_pair", method: "POST /v1/auth/owner/pair/finish")
            if wrongProofOrigin { challenge["origin"] = "https://other.invalid" }
            pairChallenge = challenge
            challenge["approval_id"] = approval
            reply.json(["data": challenge], headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/auth/owner/pair/finish"):
            guard pairFieldsValid(fields), let pairChallenge, let key, verify(fields, challenge: pairChallenge, key: key)
            else { deny(reply); return }
            self.pairChallenge = nil
            credentials(reply)
        case ("POST", "/v1/auth/owner/challenges") where acceptsOwner:
            guard let method = fields["method"] as? String, let command = fields["command_id"] as? String,
                  let digest = fields["payload_sha256"] as? String else { deny(reply); return }
            var challenge = challenge(purpose: "owner_command", method: method)
            challenge["command_id"] = command
            challenge["payload_sha256"] = digest
            challenge["project_id"] = fields["project_id"] ?? NSNull()
            commandChallenge = challenge
            reply.json(["data": challenge], headers: ["Cache-Control": "no-store"])
        default:
            handleAuthentication(request, reply: reply)
        }
    }

    private func handleAuthentication(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) {
        let fields = request.fields
        switch (request.method, request.path) {
        case ("POST", "/v1/auth/token/challenge"):
            guard request.headers["authorization"] == "Bearer \(refresh)" else { deny(reply, status: 401); return }
            let challenge = challenge(purpose: "token_refresh", method: "POST /v1/auth/token/refresh")
            refreshChallenge = challenge
            reply.json(["data": challenge], headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/auth/token/refresh"):
            guard request.headers["authorization"] == "Bearer \(refresh)", let refreshChallenge, let key,
                  verify(fields, challenge: refreshChallenge, key: key) else { deny(reply); return }
            self.refreshChallenge = nil
            rotations += 1
            refresh = "owner.refresh.\(UUID().uuidString.lowercased()).\(Self.randomSecret())"
            if dropRefreshReply { dropRefreshReply = false; reply.drop() }
            else { credentials(reply) }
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

    func verifiesCommand(_ request: LoopbackHTTPS.Request, projectIDInBody: Bool = false) -> Bool {
        lock.withLock {
            guard let key, let challenge = commandChallenge, request.headers["checklist-device-id"] == issuer,
                  request.headers["authorization"] == "Bearer \(access)",
                  request.headers["checklist-command-id"] == challenge["command_id"] as? String,
                  let digest = challenge["payload_sha256"] as? String else { return false }
            var args = request.fields
            if projectIDInBody {
                guard let project = args.removeValue(forKey: "project_id") as? String,
                      let scope = challenge["project_id"] as? String, project.utf8.elementsEqual(scope.utf8) else {
                    return false
                }
            }
            let logical: [String: Any] = ["method": challenge["method"]!, "project_id": challenge["project_id"]!,
                                         "args": args]
            guard let body = try? JSONSerialization.data(withJSONObject: logical, options: [.sortedKeys, .withoutEscapingSlashes]),
                  body.sha256 == digest else { return false }
            commandChallenge = nil
            return verify([
                "signature": request.headers["checklist-signature"] ?? "",
                "challenge_id": request.headers["checklist-challenge-id"] ?? "",
                "command_id": request.headers["checklist-command-id"] ?? "",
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

    static func randomSecret() -> String {
        Data((0..<32).map { _ in UInt8.random(in: .min ... .max) }).base64URL
    }
}

final class Record<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var items: [T] = []

    var values: [T] { lock.withLock { items } }

    @discardableResult func add(_ value: T) -> Int {
        lock.withLock { items.append(value); return items.count }
    }
}

// Exercise actual Security persistence in a disposable file keychain. The SwiftPM
// test runner has no app Keychain entitlement and does not touch the login vault.
final class FixtureKeychain: PrivateStorage, @unchecked Sendable {
    private let keychain: SecKeychain
    init(_ keychain: SecKeychain) { self.keychain = keychain }

    private func query(_ account: String) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrAccount: account,
         kSecAttrService: "Checklist.mock", kSecMatchSearchList: [keychain]]
    }

    func read(_ account: String) throws -> Data? {
        var fields = query(account)
        fields[kSecReturnData] = true
        fields[kSecMatchLimit] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(fields as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw ClientError.keychain(status) }
        return data
    }

    func write(_ data: Data, to account: String) throws {
        var fields = query(account)
        let status = SecItemUpdate(fields as CFDictionary, [kSecValueData: data] as CFDictionary)
        if status == errSecSuccess { return }
        guard status == errSecItemNotFound else { throw ClientError.keychain(status) }
        fields[kSecMatchSearchList] = nil
        fields[kSecUseKeychain] = keychain
        fields[kSecValueData] = data
        let added = SecItemAdd(fields as CFDictionary, nil)
        guard added == errSecSuccess else { throw ClientError.keychain(added) }
    }
}
