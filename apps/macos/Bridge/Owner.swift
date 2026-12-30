import CryptoKit
import Foundation
import LocalAuthentication

// The bundle links PrivateFileStore directly. Keep its on-disk format, permissions,
// descriptor-relative path checks, exclusive updates and read-back verification.
enum ClientError: Error {
    case fileStore(Int32), credentialMismatch
}

enum OwnerStoreEpoch {
    // No record cache in this process. PrivateFileStore only returns this stamp to callers.
    static func bump() -> UInt64 { 0 }
}

extension String {
    var opaqueID: Data { Data(utf8) }
    var isWireUUID: Bool { UUID(uuidString: self)?.uuidString.lowercased() == self }
}

extension Data {
    var sha256: String { SHA256.hash(data: self).map { String(format: "%02x", $0) }.joined() }
}

struct Installation: Codable, Equatable {
    let origin, serverID, incarnation, authorityEpoch: String
    var account: String { ["owner", origin, serverID, incarnation, authorityEpoch].joined(separator: "\n") }
}

struct Device: Codable {
    struct Key: Codable { let publicKey, sealedReference: Data }
    struct Scope: Codable, Equatable {
        let origin, serverID, incarnation, authorityEpoch, issuer, issuerGeneration: String
        var installation: Installation {
            Installation(origin: origin, serverID: serverID, incarnation: incarnation, authorityEpoch: authorityEpoch)
        }
    }
    struct Binding: Codable { let scope: Scope, refresh: String? }
    let key: Key
    let binding: Binding
    let preparedIssuer: String?

    func signer() throws -> SecureEnclave.P256.Signing.PrivateKey {
        try key.signer()
    }
}

extension Device.Key {
    func signer() throws -> SecureEnclave.P256.Signing.PrivateKey {
        let context = LAContext()
        context.interactionNotAllowed = true
        let signer = try SecureEnclave.P256.Signing.PrivateKey(
            dataRepresentation: sealedReference, authenticationContext: context
        )
        guard signer.publicKey.x963Representation == publicKey else { throw ClientError.credentialMismatch }
        return signer
    }
}

struct Owner {
    let store: PrivateFileStore
    let pin: Installation
    let device: Device

    init(store: PrivateFileStore, origin: String) throws {
        let decoder = JSONDecoder()
        guard let rawPin = try store.read("pin:" + origin) else { throw ClientError.credentialMismatch }
        let pin = try decoder.decode(Installation.self, from: rawPin)
        guard pin.origin == origin, pin.serverID.isWireUUID, pin.incarnation.isWireUUID,
              let raw = try store.read(pin.account) else { throw ClientError.credentialMismatch }
        let device = try decoder.decode(Device.self, from: raw)
        let scope = device.binding.scope
        guard device.preparedIssuer == nil, scope.installation == pin, scope.issuer.isWireUUID,
              Self.validGeneration(scope.issuerGeneration), Self.validGeneration(pin.authorityEpoch)
        else { throw ClientError.credentialMismatch }
        self.store = store
        self.pin = pin
        self.device = device
    }

    static func validGeneration(_ value: String) -> Bool {
        Int64(value).map { $0 > 0 && String($0) == value } ?? false
    }

    // Store the desktop journal key apart from the encrypted journal. Bind it
    // to this installation, owner and signing key without changing their record.
    func journalKey(fingerprint: Data, create: Bool) throws -> Data {
        guard fingerprint == Data(SHA256.hash(data: device.key.publicKey))
        else { throw ClientError.credentialMismatch }
        let scope = device.binding.scope
        let account = ["desktop-journal-v1", pin.account, scope.issuer,
                       scope.issuerGeneration, device.key.publicKey.sha256].joined(separator: "\n")
        if create, try store.read(account) == nil {
            try store.update(account) { existing in
                if let existing { return existing }
                return SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) }
            }
        }
        guard let saved = try store.read(account), saved.count == 32 else { throw ClientError.credentialMismatch }
        return saved
    }

    func replaceRefresh(_ value: String?, expected: String?) throws {
        try store.update(pin.account) { raw in
            guard let raw, let current = try? JSONDecoder().decode(Device.self, from: raw),
                  current.preparedIssuer == nil, current.binding.scope == device.binding.scope,
                  current.key.publicKey == device.key.publicKey, current.key.sealedReference == device.key.sealedReference,
                  current.binding.refresh == expected, try store.read("pin:" + pin.origin).map({
                      try JSONDecoder().decode(Installation.self, from: $0)
                  }) == pin else { throw ClientError.credentialMismatch }
            // Preserve unrecognized fields so the rollback app can reopen this record.
            guard var record = try JSONSerialization.jsonObject(with: raw) as? [String: Any],
                  var binding = record["binding"] as? [String: Any] else { throw ClientError.credentialMismatch }
            binding["refresh"] = value
            record["binding"] = binding
            return try JSONSerialization.data(withJSONObject: record)
        }
    }
}
extension Owner {
    private var legacyAccount: String {
        let scope = device.binding.scope
        let fields = [scope.origin, scope.serverID, scope.incarnation, scope.authorityEpoch,
                      scope.issuer, scope.issuerGeneration]
        return "journal:" + Data(fields.joined(separator: "\n").utf8).sha256
    }

    func legacyJournal() throws -> Data? { try store.read(legacyAccount) }

    static func fixtureJournal() throws -> Data {
        let id = UUID().uuidString.lowercased()
        let args = try JSONEncoder().encode(["title": "Pending", "epic_id": "epic", "brief": "Notes"]).base64EncodedString()
        let capture = try JSONSerialization.data(withJSONObject: [
            "identity": UUID().uuidString, "brief": "Unsent notes",
            "title": "Unsent", "project": "desktop-smoke", "epic": "", "pending": false,
        ]).base64EncodedString()
        return try JSONSerialization.data(withJSONObject: [
            "commands": [["admission": ["command_id": id, "command_admission": "fixture"],
                          "intent": ["method": "task_create", "arguments": args, "idInBody": false,
                                     "target": ["form": "capture:" + UUID().uuidString, "projectID": "desktop-smoke"], "pathArgumentNames": []]]],
            "drafts": [["target": ["form": "ticket-capture"], "content": capture],
                       ["target": ["form": "strip-note:task:" + Data("cross-view".utf8).sha256, "projectID": "desktop-smoke"],
                        "content": Data(#"{"body":"Imported draft"}"#.utf8).base64EncodedString()]],
        ])
    }

    func prepareFixtureJournal() throws -> Data {
        guard store.bundleID == "org.checklist.fixture", pin.origin == "https://127.0.0.1:59837",
              try legacyJournal() == nil else { throw ClientError.credentialMismatch }
        let data = try Self.fixtureJournal()
        try store.write(data, to: legacyAccount)
        return data
    }
}
