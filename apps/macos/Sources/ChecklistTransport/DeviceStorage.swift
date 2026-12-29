import CoreGraphics
import CryptoKit
import Foundation
import LocalAuthentication
import Security

package typealias DeviceSigner = (Data) throws -> Data

package protocol DeviceSigning: Sendable {
    func publicKey(in installation: OwnerInstallation) throws -> Data
    func checkSigning(in installation: OwnerInstallation) throws
    func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner
}

extension DeviceSigning { package func checkSigning(in installation: OwnerInstallation) throws {} }

struct EnclaveDevice: DeviceSigning {
    let storage: OwnerDeviceStore
    var screenLocked: @Sendable () -> Bool = EnclaveDevice.sessionScreenLocked
    static let protection = kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String
    static let flags: SecAccessControlCreateFlags = [.privateKeyUsage]
    private static let localProbe = Data("checklist-local-signing-probe".utf8)

    static func sessionScreenLocked() -> Bool {
        ((CGSessionCopyCurrentDictionary() as? [String: Any])?["CGSSessionScreenIsLocked"] as? NSNumber)?.boolValue == true
    }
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
    func checkSigning(in installation: OwnerInstallation) throws {
        guard let record = try? storage.read(installation)?.key else { return }
        do { _ = try sign(Self.localProbe, with: record) }
        catch let error as ClientError where error == .signingLocked || error == .signingUnavailable { throw error }
        catch {}
    }
    func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner {
        guard let record = try storage.read(installation)?.key else { throw ClientError.pairingRequired }
        return { try self.sign($0, with: record) }
    }

    private func sign(_ message: Data, with record: OwnerDeviceRecord.Key) throws -> Data {
        do {
            let key = try SecureEnclave.P256.Signing.PrivateKey(
                dataRepresentation: record.sealedReference, authenticationContext: Self.noninteractive()
            )
            guard key.publicKey.x963Representation == record.publicKey else { throw ClientError.invalidProof }
            return try key.signature(for: message).rawRepresentation
        } catch let error as ClientError { throw error }
        catch { throw screenLocked() ? ClientError.signingLocked : ClientError.signingUnavailable }
    }
}
