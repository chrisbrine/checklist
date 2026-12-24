import CryptoKit
import Foundation
import LocalAuthentication
import Security

typealias DeviceSigner = (Data) throws -> Data

protocol DeviceSigning: Sendable {
    func publicKey(in installation: OwnerInstallation) throws -> Data
    func canSign(in installation: OwnerInstallation) -> Bool
    func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner
}

extension DeviceSigning { func canSign(in installation: OwnerInstallation) -> Bool { true } }

struct EnclaveDevice: DeviceSigning {
    let storage: OwnerDeviceStore
    static let protection = kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String
    static let flags: SecAccessControlCreateFlags = [.privateKeyUsage]
    private static let localProbe = Data("checklist-local-signing-probe".utf8)

    func publicKey(in installation: OwnerInstallation) throws -> Data {
        if let key = try storage.read(installation)?.key { return key.publicKey }
        let record = try storage.update(installation) { if $0.key == nil { $0.key = try Self.makeSigningKey() } }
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

    static func noninteractive() -> LAContext { let context = LAContext(); context.interactionNotAllowed = true; return context }

    func canSign(in installation: OwnerInstallation) -> Bool {
        guard let record = try? storage.read(installation)?.key else { return true }
        do { _ = try Self.sign(Self.localProbe, with: record); return true }
        catch ClientError.signingUnavailable { return false } catch { return true }
    }

    func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner {
        guard let record = try storage.read(installation)?.key else { throw ClientError.pairingRequired }
        return { try Self.sign($0, with: record) }
    }

    private static func sign(_ message: Data, with record: OwnerDeviceRecord.Key) throws -> Data {
        do {
            let key = try SecureEnclave.P256.Signing.PrivateKey(
                dataRepresentation: record.sealedReference, authenticationContext: noninteractive()
            )
            guard key.publicKey.x963Representation == record.publicKey else { throw ClientError.invalidProof }
            return try key.signature(for: message).rawRepresentation
        } catch let error as ClientError { throw error } catch { throw ClientError.signingUnavailable }
    }
}
