import CryptoKit
import Foundation

public enum OwnerKeyPreparation {
    private static let bundleID = "org.checklist.app"
    private static let move = PrivateFileStore(root: URL.applicationSupportDirectory.appending(path: "Checklist Move"),
                                               bundleID: bundleID)
    private static let ownerStore = OwnerDeviceStore(files: PrivateFileStore.application(bundleID: bundleID))
    private static let pairingCommand = "--finish-owner-pairing"
    private static let backupCommand = "--capture-cutover-backup"

    private struct Owner: Codable {
        let device: String
        let principal: String
        let fingerprint: String
        let scope: PromotionScope
    }

    public static func handles(_ command: String?) -> Bool {
        switch command {
        case "--prepare-cutover-owner", "--sign-promotion-approval", RetainedResumeScope.command,
             pairingCommand, backupCommand: true
        default: false
        }
    }

    @MainActor
    public static func runIfRequested() async -> Int32? {
        let args = Array(CommandLine.arguments.dropFirst())
        guard let command = args.first, handles(command) else { return nil }
        guard Bundle.main.bundleIdentifier == bundleID else { return 1 }
        do {
            return try await run(command, arguments: Array(args.dropFirst()))
        } catch {
            let status: Int
            if case ClientError.fileStore(let code) = error { status = Int(code) }
            else if case ClientError.refused(let code, _) = error { status = code }
            else if let error = error as? ClientError { print("\(command): \(error)"); return 1 }
            else { status = (error as NSError).code }
            print("\(command): status \(status)")
            return 1
        }
    }

    private static func run(_ command: String, arguments: [String]) async throws -> Int32 {
        switch command {
        case "--prepare-cutover-owner":
            guard arguments.isEmpty || arguments == ["--replace"] else { throw ClientError.invalidRequest }
            try await prepare(replacing: !arguments.isEmpty)
        case "--sign-promotion-approval", RetainedResumeScope.command:
            guard arguments.count == 2 else { throw ClientError.invalidRequest }
            try await approve(arguments[0], output: arguments[1], command: command)
        case pairingCommand:
            guard arguments.count <= 1 else { throw ClientError.invalidRequest }
            try await finishPairing(project: arguments.first)
        case backupCommand:
            guard let project = arguments.first,
                  arguments.count == 1 ||
                    (arguments.count == 3 && arguments[1] == "--retry-rejected" && arguments[2].isWireUUID)
            else { throw ClientError.invalidRequest }
            return try await captureBackup(project: project, rejectedOperation: arguments.count == 3 ? arguments[2] : nil)
        default: throw ClientError.invalidRequest
        }
        return 0
    }

    private static func finishPairing(project: String?) async throws {
        let lock = try move.lockExistingRoot()
        defer { try? lock.close() }
        let (owner, installation) = try prepared()
        let client = ChecklistClient(origin: installation.origin)
        try await client.finishImportedOwner(installation: installation, issuer: owner.device, project: project)
        UserDefaults.standard.set(installation.origin.description, forKey: "serverOrigin")
        await client.close()
        print("Imported owner verified and refresh credential saved.")
    }

    private static func captureBackup(project: String, rejectedOperation: String?) async throws -> Int32 {
        let lock = try move.lockExistingRoot()
        defer { try? lock.close() }
        let (owner, installation) = try prepared()
        let client = ChecklistClient(origin: installation.origin)
        try await client.finishImportedOwner(installation: installation, issuer: owner.device, project: project)
        let result = try await client.captureCutoverBackup(project: project, rejectedOperation: rejectedOperation)
        await client.close()
        print(String(decoding: try JSONEncoder().encode(result), as: UTF8.self))
        return ["accepted", "succeeded"].contains(result.command_outcome) ? 0 : 1
    }

    private static func prepare(replacing: Bool) async throws {
        let scope = try decode(PromotionScope.self, name: "promotion-scope.json")
        try scope.validate()
        let installation = try scope.target.installation()
        let previous = try move.readPrivate("owner.json")
        let previousKey = try move.readPrivate("owner.sec1")
        guard replacing || (previous == nil && previousKey == nil) else { throw ClientError.fileStore(EEXIST) }
        let prior = try previous.map { try JSONDecoder().decode(Owner.self, from: $0) }
        guard prior.map({ $0.scope == scope }) != false else { throw ClientError.credentialMismatch }
        let device = prior?.device ?? UUID().uuidString.lowercased()
        let principal = prior?.principal ?? UUID().uuidString.lowercased()
        let key = try ownerStore.prepare(installation, issuer: device, replacing: replacing, makeKey: EnclaveDevice.makeSigningKey)
        try await verifyKey(key, installation: installation)
        try prepareRecovery()
        let metadata = Owner(device: device, principal: principal, fingerprint: key.publicKey.sha256, scope: scope)
        try move.writePrivate(key.publicKey, named: "owner.sec1", replacing: replacing)
        try move.writePrivate(JSONEncoder().encode(metadata), named: "owner.json", replacing: replacing)
        print("Owner key prepared and signed without interaction. Recovery key prepared.")
    }

    private static func prepareRecovery() throws {
        let recovery = PrivateFileStore(root: move.root.appending(path: "recovery"), bundleID: bundleID)
        let priorKey = try recovery.readPrivate("private.pem")
        let priorPublic = try move.readPrivate("recovery.sec1")
        guard priorKey != nil || priorPublic == nil else { throw ClientError.credentialMismatch }
        let key = try priorKey.map { try P256.Signing.PrivateKey(pemRepresentation: String(decoding: $0, as: UTF8.self)) }
            ?? P256.Signing.PrivateKey()
        let publicKey = key.publicKey.x963Representation
        if priorKey == nil { try recovery.writePrivate(Data(key.pemRepresentation.utf8), named: "private.pem") }
        guard priorPublic == nil || priorPublic == publicKey else { throw ClientError.credentialMismatch }
        if priorPublic == nil { try move.writePrivate(publicKey, named: "recovery.sec1") }
    }

    private static func verifyKey(_ key: OwnerDeviceRecord.Key, installation: OwnerInstallation) async throws {
        let signer = try await EnclaveDevice(storage: ownerStore).authorizeSigning(in: installation, ownerAction: false)
        let probe = Data("Checklist owner key preparation check".utf8)
        let publicKey = try P256.Signing.PublicKey(x963Representation: key.publicKey)
        guard publicKey.isValidSignature(try .init(rawRepresentation: signer(probe)), for: probe)
        else { throw ClientError.invalidProof }
    }

    private static func approve(_ input: String, output: String, command: String) async throws {
        let inputFile = try attemptFile(input)
        let outputFile = try attemptFile(output)
        let resume = command == RetainedResumeScope.command
        if resume { try RetainedResumeScope.checkPaths(input: input, output: output, root: move.root) }
        let (owner, installation) = try prepared()
        let verifier = try P256.Signing.PublicKey(x963Representation: required("verifier.sec1", in: move))
        guard verifier.x963Representation.sha256 != owner.fingerprint else { throw ClientError.invalidProof }
        let signer = try await EnclaveDevice(storage: ownerStore).authorizeSigning(in: installation, ownerAction: false)
        let request = try required(inputFile.1, in: inputFile.0)
        let response = if resume {
            try RetainedResumeScope.productionSign(
                .init(receipt: request, marker: required("retained-import.json", in: inputFile.0),
                      verification: required("verification.json", in: inputFile.0)),
                authority: .init(scope: owner.scope, device: owner.device, verifier: verifier),
                ownerFingerprint: owner.fingerprint, using: signer
            )
        } else {
            try JSONEncoder().encode(PromotionApproval.sign(
                request, scope: owner.scope, device: owner.device, verifier: verifier, using: signer
            ))
        }
        try outputFile.0.writePrivate(response, named: outputFile.1)
    }

    private static func prepared() throws -> (Owner, OwnerInstallation) {
        let metadata = try decode(Owner.self, name: "owner.json")
        try metadata.scope.validate()
        let installation = try metadata.scope.target.installation()
        let record = try ownerStore.read(installation)
        guard (record?.preparedIssuer ?? record?.binding?.scope.issuer) == metadata.device,
              record?.key?.publicKey.sha256 == metadata.fingerprint,
              try required("owner.sec1", in: move).sha256 == metadata.fingerprint
        else { throw ClientError.credentialMismatch }
        return (metadata, installation)
    }

    private static func attemptFile(_ path: String) throws -> (PrivateFileStore, String) {
        let prefix = move.root.path + "/"
        let components = path.split(separator: "/", omittingEmptySubsequences: false)
        guard path.hasPrefix(prefix), !components.dropFirst().contains(where: { $0.isEmpty || $0 == "." || $0 == ".." })
        else { throw ClientError.invalidRequest }
        let file = URL(fileURLWithPath: path)
        return (.init(root: file.deletingLastPathComponent(), bundleID: bundleID), file.lastPathComponent)
    }

    private static func required(_ name: String, in store: PrivateFileStore) throws -> Data {
        guard let data = try store.readPrivate(name) else { throw ClientError.fileStore(ENOENT) }
        return data
    }

    private static func decode<T: Decodable>(_ type: T.Type, name: String) throws -> T {
        let data = try required(name, in: move)
        try CanonicalJSON.validate(data)
        return try JSONDecoder().decode(type, from: data)
    }
}
