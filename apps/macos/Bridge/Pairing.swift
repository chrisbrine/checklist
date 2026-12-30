import AppKit
import CryptoKit
import LocalAuthentication
import Security

// Only the loopback integration process uses this private, disposable root.
// A normal launch never accepts a path or trust anchor from the page.
struct Provisioning {
    let store: PrivateFileStore
    let origin: String
    private var account: String { "desktop-prepared-v1:" + origin }

    static func context(origin: String, fixture: Bool) throws -> Self {
        let args = ProcessInfo.processInfo.arguments
        if fixture {
            guard args.count == 4, args[1] == "--smoke-test", args[2] == "--fixture-ca" else {
                throw ClientError.credentialMismatch
            }
            // Foundation can abbreviate /private/var back to the /var symlink,
            // which PrivateFileStore correctly refuses. Use the physical path.
            guard let temp = ProcessInfo.processInfo.environment["TMPDIR"],
                  let physical = realpath(temp, nil) else { throw ClientError.fileStore(errno) }
            defer { free(physical) }
            let root = URL(filePath: String(cString: physical), directoryHint: .isDirectory)
                .appending(path: "owner-fixture-\(ProcessInfo.processInfo.processIdentifier)", directoryHint: .isDirectory)
            return Self(store: .init(root: root, bundleID: "org.checklist.fixture"), origin: "https://127.0.0.1:59837")
        }
        guard !args.contains("--smoke-test") else { throw ClientError.credentialMismatch }
        return Self(store: .application(bundleID: "org.checklist.app"), origin: origin)
    }

    func perform(_ op: Int32, data: Data) throws -> Data {
        if op == 13 { try reset(); return Data() }
        if op == 14 { return try replacement()?.key.publicKey ?? Data() }
        let change = try pendingReplacement()
        if op == 15 { return try change?.pin.map { try JSONEncoder().encode($0) } ?? Data() }
        let key: Device.Key
        if let change {
            key = change.key
            if op == 8 { return try key.signer().publicKey.x963Representation }
        } else {
            if try installation() != nil {
                guard op == 8 else { throw ClientError.credentialMismatch }
                return Data()
            }
            if op == 8 { return try prepare() }
            guard let raw = try store.read(account) else { throw ClientError.credentialMismatch }
            key = try JSONDecoder().decode(Device.Key.self, from: raw)
        }
        return try use(key, operation: op, data: data)
    }

    private func use(_ key: Device.Key, operation op: Int32, data: Data) throws -> Data {
        switch op {
        case 9:
            return try MainActor.assumeIsolated { try ask(data, key: key) }
        case 10:
            return try key.signer().signature(for: data).rawRepresentation
        case 11:
            try finish(key: key, data: data)
            return Data()
        default: throw ClientError.credentialMismatch
        }
    }

    private func prepare() throws -> Data {
        try store.update(account) { existing in
            if let existing { return existing }
            return try JSONEncoder().encode(Self.generate())
        }
        guard let bytes = try store.read(account) else { throw ClientError.credentialMismatch }
        let key = try JSONDecoder().decode(Device.Key.self, from: bytes)
        return try key.signer().publicKey.x963Representation
    }

    private struct Confirmation: Decodable { let scope: Device.Scope; let publicKey: Data; let refresh: String }

    private func finish(key: Device.Key, data: Data) throws {
        let input = try JSONDecoder().decode(Confirmation.self, from: data)
        let scope = input.scope
        let pin = scope.installation
        guard pin.origin == origin, scope.issuer.isWireUUID, pin.serverID.isWireUUID, pin.incarnation.isWireUUID,
              Owner.validGeneration(scope.authorityEpoch), Owner.validGeneration(scope.issuerGeneration),
              key.publicKey == input.publicKey else { throw ClientError.credentialMismatch }
        let device = Device(key: key, binding: .init(scope: scope, refresh: input.refresh), preparedIssuer: nil)
        _ = try device.signer()
        let change = try pendingReplacement()
        if let prior = change?.pin, prior != pin { throw ClientError.credentialMismatch }
        try save(device, pin: pin, change: change)
        try store.update("pin:" + origin) { existing in
            if let existing {
                guard try JSONDecoder().decode(Installation.self, from: existing) == pin else {
                    throw ClientError.credentialMismatch
                }
                return existing
            }
            return try JSONEncoder().encode(pin)
        }
        _ = try Owner(store: store, origin: origin).device.signer()
    }

    private func save(_ device: Device, pin: Installation, change: Replacement?) throws {
        try store.update(pin.account) { existing in
            if let change, change.pin != nil {
                guard existing?.sha256 == change.previous, device.key.publicKey == change.key.publicKey else {
                    throw ClientError.credentialMismatch
                }
            } else if let existing {
                let prior = try JSONDecoder().decode(Device.self, from: existing)
                guard prior.binding.scope == device.binding.scope, prior.key.publicKey == device.key.publicKey,
                      prior.preparedIssuer == nil else { throw ClientError.credentialMismatch }
            }
            return try JSONEncoder().encode(device)
        }
    }

    @MainActor private func ask(_ data: Data, key: Device.Key) throws -> Data {
        guard let server = String(data: data, encoding: .utf8), server.isWireUUID else { throw ClientError.credentialMismatch }
        _ = NSApplication.shared
        let alert = NSAlert()
        alert.messageText = "Pair or recover Checklist"
        alert.informativeText = "Check this server and approve this device before entering your pairing details.\n\n\(origin)\nServer \(server)\nDevice fingerprint \(key.publicKey.sha256)"
        let approval = NSTextField()
        approval.placeholderString = "Approval ID"
        let code = NSSecureTextField()
        code.placeholderString = "One-time pairing code"
        let fields = NSStackView(views: [approval, code])
        fields.orientation = .vertical
        fields.frame = NSRect(x: 0, y: 0, width: 420, height: 60)
        fields.alignment = .width
        alert.accessoryView = fields
        alert.addButton(withTitle: "Pair this device")
        alert.addButton(withTitle: "Cancel")
        alert.window.initialFirstResponder = approval
        guard alert.runModal() == .alertFirstButtonReturn else { throw ClientError.credentialMismatch }
        return try JSONEncoder().encode(["approval": approval.stringValue, "code": code.stringValue])
    }
}
