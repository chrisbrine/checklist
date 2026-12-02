import CryptoKit
import Foundation
import LocalAuthentication
import Security

protocol PrivateStorage: Sendable {
    func read(_ account: String) throws -> Data?
    func write(_ data: Data, to account: String) throws
}

struct KeychainStorage: PrivateStorage {
    let service: String
    let accessGroup: String
    private func query(_ account: String) -> [CFString: Any] {
        [
            kSecClass: kSecClassGenericPassword, kSecAttrAccount: account,
            kSecAttrService: service, kSecUseDataProtectionKeychain: true,
            kSecAttrAccessGroup: accessGroup, kSecAttrSynchronizable: false,
        ]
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
        fields[kSecAttrAccessible] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        fields[kSecValueData] = data
        let added = SecItemAdd(fields as CFDictionary, nil)
        guard added == errSecSuccess else { throw ClientError.keychain(added) }
    }


}

protocol DeviceSigning: Sendable {
    func publicKey(in account: String) throws -> Data
    func sign(_ message: Data, in account: String, reason: String) async throws -> Data
}

struct EnclaveDevice: DeviceSigning {
    let storage: any PrivateStorage

    private struct Key: Codable {
        let publicKey: Data
        let sealedReference: Data
    }

    func publicKey(in account: String) throws -> Data {
        if let key = try storage.read(account) {
            return try JSONDecoder().decode(Key.self, from: key).publicKey
        }
        guard SecureEnclave.isAvailable else { throw ClientError.presenceRequired }
        var failure: Unmanaged<CFError>?
        guard let access = SecAccessControlCreateWithFlags(
            nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage, .userPresence], &failure
        ) else { throw ClientError.presenceRequired }
        let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
        let value = Key(publicKey: key.publicKey.x963Representation, sealedReference: key.dataRepresentation)
        try storage.write(JSONEncoder().encode(value), to: account)
        return value.publicKey
    }

    func sign(_ message: Data, in account: String, reason: String) async throws -> Data {
        guard let data = try storage.read(account) else { throw ClientError.pairingRequired }
        let record = try JSONDecoder().decode(Key.self, from: data)
        return try await Task.detached {
            let context = LAContext()
            context.localizedReason = reason
            context.touchIDAuthenticationAllowableReuseDuration = 0
            defer { context.invalidate() }
            do {
                let key = try SecureEnclave.P256.Signing.PrivateKey(
                    dataRepresentation: record.sealedReference, authenticationContext: context
                )
                return try key.signature(for: message).rawRepresentation
            } catch { throw ClientError.presenceRequired }
        }.value
    }
}
