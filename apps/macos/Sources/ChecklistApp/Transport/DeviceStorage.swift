import CryptoKit
import Foundation
import LocalAuthentication
import Security

typealias DeviceSigner = (Data) throws -> Data

protocol DeviceSigning: Sendable {
    func publicKey(in installation: OwnerInstallation) throws -> Data
    func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner
}

struct EnclaveDevice: DeviceSigning {
    let storage: OwnerDeviceStore

    static let protection = kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String
    static let flags: SecAccessControlCreateFlags = [.privateKeyUsage]

    func publicKey(in installation: OwnerInstallation) throws -> Data {
        if let key = try storage.read(installation)?.key { return key.publicKey }
        let record = try storage.update(installation) { record in
            if record.key == nil { record.key = try Self.makeSigningKey() }
        }
        guard let key = record.key else { throw ClientError.pairingRequired }
        return key.publicKey
    }

    static func makeSigningKey() throws -> OwnerDeviceRecord.Key {
        guard SecureEnclave.isAvailable, let access = SecAccessControlCreateWithFlags(
            nil, protection as CFString, flags, nil
        ) else { throw ClientError.signingUnavailable }
        let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access, authenticationContext: noninteractive())
        return .init(publicKey: key.publicKey.x963Representation, sealedReference: key.dataRepresentation)
    }

    static func noninteractive() -> LAContext {
        let context = LAContext()
        context.interactionNotAllowed = true
        return context
    }

    func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner {
        guard let record = try storage.read(installation)?.key else { throw ClientError.pairingRequired }
        return { message in
            do {
                let key = try SecureEnclave.P256.Signing.PrivateKey(
                    dataRepresentation: record.sealedReference, authenticationContext: Self.noninteractive()
                )
                guard key.publicKey.x963Representation == record.publicKey else { throw ClientError.invalidProof }
                return try key.signature(for: message).rawRepresentation
            } catch { throw ClientError.signingUnavailable }
        }
    }
}
