import CryptoKit
import Foundation

public enum OwnerFileStoreCheck {
    public static func handles(_ command: String?) -> Bool { command == "--file-store-self-check" }

    public static func requestedStatus() async -> Int32? {
        let arguments = CommandLine.arguments.dropFirst()
        guard handles(arguments.first) else { return nil }
        guard arguments.count == 1, let path = ProcessInfo.processInfo.environment["CHECKLIST_DATA_ROOT"],
              path.hasPrefix("/"), let bundleID = Bundle.main.bundleIdentifier,
              bundleID != "org.checklist.app.remote-smoke" else {
            print("setup=\(EINVAL)")
            return 1
        }
        let files = PrivateFileStore(root: URL(fileURLWithPath: path, isDirectory: true), bundleID: bundleID)
        do {
            try step("setup") { try files.verifyEmptyRoot() }
            try await run(files)
            return 0
        } catch {
            return 1
        }
    }

    private static func run(_ files: PrivateFileStore) async throws {
        let uuid = UUID().uuidString.lowercased()
        let service = try JSONDecoder().decode(ServiceIdentity.self, from: Data("""
            {"server_id":"\(uuid)","incarnation":"\(uuid)","authority_epoch":"1","version":"probe","capabilities":[]}
            """.utf8))
        let origin = try ServerOrigin("https://localhost")
        let installation = OwnerInstallation(origin: origin, service: service)
        let store = OwnerDeviceStore(files: files)
        let scope = InstallationScope(origin: origin, serverID: uuid, incarnation: uuid, authorityEpoch: "1",
                                      issuer: uuid, issuerGeneration: "1")
        let key = try step("create_key", EnclaveDevice.makeSigningKey)
        let credential = "synthetic credential"
        try step("save") {
            try store.update(installation) {
                $0.key = key
                $0.binding = OwnerBinding(scope: scope, refresh: credential)
            }
        }
        try step("read_back") {
            let record = try store.read(installation)
            guard record?.key == key, record?.binding?.scope == scope, record?.binding?.refresh == credential else {
                throw ClientError.fileStore(EIO)
            }
        }
        try step("modes") { try files.verifyModes(installation.account) }
        try await sign(using: store, installation: installation, key: key)
        try step("delete") {
            try files.update(installation.account) { _ in nil }
            guard try store.read(installation) == nil else { throw ClientError.fileStore(EIO) }
        }
    }

    private static func sign(
        using store: OwnerDeviceStore, installation: OwnerInstallation, key: OwnerDeviceRecord.Key
    ) async throws {
        let signer = try await EnclaveDevice(storage: store).authorizeSigning(in: installation, ownerAction: false)
        try step("sign") {
            let probe = Data("Checklist file store check".utf8)
            let publicKey = try P256.Signing.PublicKey(x963Representation: key.publicKey)
            guard publicKey.isValidSignature(try .init(rawRepresentation: signer(probe)), for: probe)
            else { throw ClientError.invalidProof }
        }
    }

    @discardableResult
    private static func step<Value>(_ name: String, _ work: () throws -> Value) throws -> Value {
        do {
            let value = try work()
            print("\(name)=0")
            return value
        } catch {
            switch error {
            case ClientError.fileStore(let status): print("\(name)=\(status)")
            case ClientError.signingUnavailable: print("\(name)=-25291")
            default: print("\(name)=\((error as NSError).code)")
            }
            throw error
        }
    }
}
