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
        // An incomplete predecessor may be the reason for resetting. Match the
        // exact bytes archived at confirmation before decoding any Device.
        if change.pin == pin, record?.sha256 == change.previous {
            if let hash = change.previous {
                guard try store.read("previous-owner:" + hash) == record else {
                    throw ClientError.credentialMismatch
                }
            }
            return change
        }
        try verifyReplacement(change, pin, record)
        return nil
    }

    private func verifyReplacement(_ change: Replacement, _ pin: Installation, _ record: Data?) throws {
        guard change.pin == nil || change.pin == pin, let record,
              let current = try? JSONDecoder().decode(Device.self, from: record),
              current.binding.scope.installation == pin, current.preparedIssuer == nil,
              current.key.publicKey == change.key.publicKey,
              current.key.sealedReference == change.key.sealedReference else {
            throw ClientError.credentialMismatch
        }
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

@_cdecl("checklist_machine_peer")
public func checklistMachinePeer(_ descriptor: Int32) -> Int32 {
    (try? MachinePeer.verified(descriptor)) == true ? 1 : 0
}

// Match the live audit token, hardened runtime and on-disk identity. The
// channel path and ownership are checked by the native socket caller.
private enum MachinePeer {
    static let cliExecutable = "/Library/ChecklistMachine/checklist"
    static func verified(_ descriptor: Int32) throws -> Bool {
        _ = try verifyRootPeer(descriptor)
        return true
    }
    private static let cliPolicy =
        #"identifier "org.checklist.app.cli" and anchor apple generic "#
        + #"and certificate 1[field.1.2.840.113635.100.6.2.6] exists "#
        + #"and certificate leaf[field.1.2.840.113635.100.6.1.13] exists "#
        + #"and certificate leaf[subject.OU] = "M97PTQ2G59" "#
        + #"and !(entitlement["com.apple.security.get-task-allow"] exists) "#
        + #"and !(entitlement["com.apple.security.cs.disable-library-validation"] exists) "#
        + #"and !(entitlement["com.apple.security.cs.allow-dyld-environment-variables"] exists) "#
        + #"and !(entitlement["com.apple.security.cs.disable-executable-page-protection"] exists) "#
        + #"and !(entitlement["com.apple.security.cs.allow-unsigned-executable-memory"] exists)"#

    private static func verifyRootPeer(_ fd: Int32) throws -> Data {
        let token = try readRootAuditToken(fd)
        try verifyCLISignature(auditToken: token)
        guard try readRootAuditToken(fd) == token else { throw ClientError.credentialMismatch }
        return token
    }

    private static func readRootAuditToken(_ fd: Int32) throws -> Data {
        var uid: uid_t = 0, gid: gid_t = 0, pid: pid_t = 0
        var pidLen = socklen_t(MemoryLayout<pid_t>.size)
        var raw = [UInt32](repeating: 0, count: 8)
        var rawLen = socklen_t(raw.count * MemoryLayout<UInt32>.size)
        let got = getpeereid(fd, &uid, &gid) == 0
            && getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &pid, &pidLen) == 0
            && getsockopt(fd, SOL_LOCAL, LOCAL_PEERTOKEN, &raw, &rawLen) == 0
        guard got, Int(pidLen) == MemoryLayout<pid_t>.size,
              Int(rawLen) == raw.count * MemoryLayout<UInt32>.size,
              isValidRootAudit(uid: uid, gid: gid, pid: pid, raw: raw) else {
            throw ClientError.credentialMismatch
        }
        return raw.withUnsafeBytes { Data($0) }
    }

    private static func isValidRootAudit(uid: uid_t, gid: gid_t, pid: pid_t, raw: [UInt32]) -> Bool {
        uid == 0 && gid == 0 && pid > 1 && raw[1] == 0 && raw[2] == 0 && raw[5] == UInt32(pid) && raw[7] != 0
    }

    private static func verifyCLISignature(auditToken: Data) throws {
        let none = SecCSFlags(rawValue: 0)
        var req: SecRequirement?
        guard SecRequirementCreateWithString(cliPolicy as CFString, none, &req) == errSecSuccess, let req else {
            throw ClientError.credentialMismatch
        }
        let (guest, running) = try copyRunningCode(auditToken: auditToken, requirement: req)
        try verifyHardenedRuntime(guest: guest, running: running)
        try verifyOnDiskMatch(running: running, requirement: req)
    }

    private static func copyRunningCode(
        auditToken: Data, requirement: SecRequirement
    ) throws -> (SecCode, SecStaticCode) {
        let none = SecCSFlags(rawValue: 0)
        var guest: SecCode?
        var running: SecStaticCode?
        var codeURL: CFURL?
        let attrs = [kSecGuestAttributeAudit as String: auditToken] as CFDictionary
        guard SecCodeCopyGuestWithAttributes(nil, attrs, none, &guest) == errSecSuccess, let guest,
              SecCodeCheckValidity(guest, none, requirement) == errSecSuccess,
              SecCodeCopyStaticCode(guest, none, &running) == errSecSuccess, let running,
              SecCodeCopyPath(running, none, &codeURL) == errSecSuccess,
              (codeURL as URL?)?.path == cliExecutable else {
            throw ClientError.credentialMismatch
        }
        return (guest, running)
    }

    private static func verifyHardenedRuntime(guest: SecCode, running: SecStaticCode) throws {
        let csRuntime: UInt32 = 0x10000
        let csValid: UInt32 = 0x1
        let csDebugged: UInt32 = 0x10000000
        let staticInfo = try signingInfo(running, flags: SecCSFlags(rawValue: UInt32(kSecCSSigningInformation)))
        // SecCodeRef is a SecStaticCodeRef subtype in Security/CSCommon.h for dynamic info queries.
        let guestAsStatic = unsafeBitCast(guest, to: SecStaticCode.self)
        let dynamicInfo = try signingInfo(guestAsStatic, flags: SecCSFlags(rawValue: UInt32(kSecCSDynamicInformation)))
        let flags = (staticInfo[kSecCodeInfoFlags as String] as? NSNumber)?.uint32Value ?? 0
        let status = (dynamicInfo[kSecCodeInfoStatus as String] as? NSNumber)?.uint32Value ?? 0
        guard (flags & csRuntime) != 0, (status & (csValid | csDebugged)) == csValid else {
            throw ClientError.credentialMismatch
        }
    }

    private static func verifyOnDiskMatch(running: SecStaticCode, requirement: SecRequirement) throws {
        let none = SecCSFlags(rawValue: 0)
        let strict = SecCSFlags(rawValue: UInt32(kSecCSStrictValidate))
        var onDisk: SecStaticCode?
        let targetURL = URL(fileURLWithPath: cliExecutable) as CFURL
        guard SecStaticCodeCreateWithPath(targetURL, none, &onDisk) == errSecSuccess, let onDisk,
              SecStaticCodeCheckValidity(onDisk, strict, requirement) == errSecSuccess,
              try cdHash(running) == cdHash(onDisk) else {
            throw ClientError.credentialMismatch
        }
    }

    private static func signingInfo(_ code: SecStaticCode, flags: SecCSFlags) throws -> [String: Any] {
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(code, flags, &info) == errSecSuccess,
              let dict = info as? [String: Any] else {
            throw ClientError.credentialMismatch
        }
        return dict
    }

    private static func cdHash(_ code: SecStaticCode) throws -> Data {
        let dict = try signingInfo(code, flags: SecCSFlags(rawValue: UInt32(kSecCSSigningInformation)))
        guard let digest = dict[kSecCodeInfoUnique as String] as? Data, digest.count == 20 else {
            throw ClientError.credentialMismatch
        }
        return digest
    }
}
