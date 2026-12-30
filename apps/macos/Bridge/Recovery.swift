import CryptoKit
import Foundation
import LocalAuthentication
import Security

// Re-pairing is an explicit native action. Hold the current record in place
// until a replacement has a valid service approval for this installation.
extension Provisioning {
    struct Replacement: Codable {
        let pin: Installation?
        let previous: String?
        let key: Device.Key
    }

    private var recoveryAccount: String { "desktop-recovery-v1:" + origin }

    func replacement() throws -> Replacement? {
        guard let bytes = try store.read(recoveryAccount) else { return nil }
        return try JSONDecoder().decode(Replacement.self, from: bytes)
    }

    func installation() throws -> Installation? {
        guard let bytes = try store.read("pin:" + origin) else { return nil }
        let pin = try JSONDecoder().decode(Installation.self, from: bytes)
        guard pin.origin == origin else { throw ClientError.credentialMismatch }
        return pin
    }

    func pendingReplacement() throws -> Replacement? {
        guard let change = try replacement() else { return nil }
        guard let pin = try installation() else {
            guard change.pin == nil else { throw ClientError.credentialMismatch }
            return change
        }
        let record = try store.read(pin.account)
        if let record, try JSONDecoder().decode(Device.self, from: record).key.publicKey == change.key.publicKey {
            return nil
        }
        guard change.pin == pin, record?.sha256 == change.previous else { throw ClientError.credentialMismatch }
        return change
    }

    func reset() throws {
        let pin = try installation()
        let record = try pin.flatMap { try store.read($0.account) }
        if let record {
            let archive = "previous-owner:" + record.sha256
            try store.update(archive) { old in
                guard old == nil || old == record else { throw ClientError.credentialMismatch }
                return record
            }
        }
        let change = try Replacement(pin: pin, previous: record?.sha256, key: Self.generate())
        try store.write(JSONEncoder().encode(change), to: recoveryAccount)
    }

    static func generate() throws -> Device.Key {
        guard SecureEnclave.isAvailable, let acl = SecAccessControlCreateWithFlags(
            nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage], nil
        ) else { throw ClientError.credentialMismatch }
        let context = LAContext()
        context.interactionNotAllowed = true
        // CryptoKit binds this type to kSecAttrTokenIDSecureEnclave.
        let signer = try SecureEnclave.P256.Signing.PrivateKey(accessControl: acl, authenticationContext: context)
        return Device.Key(publicKey: signer.publicKey.x963Representation, sealedReference: signer.dataRepresentation)
    }
}
