import Foundation

private struct Launch: Encodable {
    let origin, digest, bundle: String
}

private struct Identity: Encodable {
    let scope: Device.Scope
    let publicKey: Data
    let refresh: String?
}

private struct Signing: Decodable {
    let scope: Device.Scope
    let publicKey, message: Data
}

private struct Rotation: Decodable {
    let previous, next: String?
    let scope: Device.Scope
    let publicKey: Data
}

private func invoke(_ code: Int32, _ input: Data) throws -> Data {
    let fixture = code >= 100
    let operation = fixture ? code - 100 : code
    let app = Bundle.main
    guard app.bundleIdentifier == "org.checklist.app",
          let digest = app.object(forInfoDictionaryKey: "ChecklistWebManifestSHA256") as? String,
          let resources = app.resourceURL else { throw ClientError.credentialMismatch }
    let origin = UserDefaults.standard.string(forKey: "serverOrigin") ?? "https://checklist.nalgrove.home.arpa:8443"
    let encoder = JSONEncoder()
    if operation == 0 {
        return try encoder.encode(Launch(origin: origin, digest: digest, bundle: resources.appending(path: "WebApp").path))
    }
    let setup = try Provisioning.context(origin: origin, fixture: fixture)
    if fixture && operation == 12 {
        return try Owner(store: setup.store, origin: setup.origin).prepareFixtureJournal()
    }
    if operation >= 8 { return try setup.perform(operation, data: input) }
    let owner = try Owner(store: setup.store, origin: setup.origin)
    if operation == 5 || operation == 6 {
        _ = try owner.device.signer()
        return try owner.journalKey(fingerprint: input, create: operation == 6)
    }
    return try execute(operation, owner: owner, input: input)
}

private func execute(_ operation: Int32, owner: Owner, input: Data) throws -> Data {
    let device = owner.device
    switch operation {
    case 1:
        return try JSONEncoder().encode(Identity(scope: device.binding.scope, publicKey: device.key.publicKey,
                                           refresh: device.binding.refresh))
    case 2:
        let request = try JSONDecoder().decode(Signing.self, from: input)
        guard request.scope == device.binding.scope, request.publicKey == device.key.publicKey
        else { throw ClientError.credentialMismatch }
        return try device.signer().signature(for: request.message).rawRepresentation
    case 3:
        let rotation = try JSONDecoder().decode(Rotation.self, from: input)
        guard rotation.scope == device.binding.scope, rotation.publicKey == device.key.publicKey
        else { throw ClientError.credentialMismatch }
        try owner.replaceRefresh(rotation.next, expected: rotation.previous)
        return Data()
    case 7:
        return try owner.legacyJournal() ?? Data()
    case 4:
        return try probe(device)
    default: throw ClientError.credentialMismatch
    }
}

private func probe(_ device: Device) throws -> Data {
    let key = try device.signer()
    let probe = Data("checklist-local-signing-probe".utf8)
    let proof = try key.signature(for: probe)
    guard key.publicKey.isValidSignature(proof, for: probe) else { throw ClientError.credentialMismatch }
    return key.publicKey.x963Representation
}

// Synchronous in-process calls only. No command-line signer or WebKit message
// handler exposes the device. The caller owns both buffers and clears secrets.
@_cdecl("checklist_owner")
public func checklistOwner(_ operation: Int32, _ input: UnsafePointer<UInt8>, _ count: Int,
                           _ output: UnsafeMutablePointer<UInt8>, _ capacity: Int) -> Int {
    autoreleasepool {
        guard count >= 0, count <= 65536 else { return -1 }
        do {
            let result = try invoke(operation, Data(bytes: input, count: count))
            guard result.count <= capacity else { return -1 }
            result.copyBytes(to: output, count: result.count)
            return result.count
        } catch ClientError.fileStore(let code) {
            if operation >= 100 { print("Isolated owner store operation \(operation - 100) failed, errno \(code)") }
            return -1
        } catch {
            if operation >= 100 {
                print("Isolated owner operation \(operation - 100) refused, code \((error as NSError).code)")
            }
            return -1
        }
    }
}
