import ChecklistTransport
import Darwin
import Foundation
import Security

struct MacPairingPeer: Equatable {
    private static let directory = "/Library/ChecklistMachine"
    private static let socket = directory + "/pairing.sock"
    private static let executable = directory + "/checklist"
    private let audit: Data

    static func read(_ descriptor: Int32) throws -> Self {
        var address = sockaddr_un()
        var size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let status = withUnsafeMutablePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getpeername(descriptor, $0, &size) }
        }
        let name = withUnsafeBytes(of: &address.sun_path) { String(bytes: $0.prefix(while: { $0 != 0 }), encoding: .utf8) }
        guard status == 0, address.sun_family == UInt8(AF_UNIX), name == socket else { throw ClientError.invalidProof }
        return try rootIdentity(descriptor)
    }

    static func rootIdentity(_ descriptor: Int32) throws -> Self {
        var uid: uid_t = 0
        var gid: gid_t = 0
        var pid: pid_t = 0
        var pidSize = socklen_t(MemoryLayout<pid_t>.size)
        var token = [UInt32](repeating: 0, count: 8)
        var tokenSize = socklen_t(token.count * MemoryLayout<UInt32>.size)
        guard getpeereid(descriptor, &uid, &gid) == 0,
              getsockopt(descriptor, SOL_LOCAL, LOCAL_PEERPID, &pid, &pidSize) == 0,
              getsockopt(descriptor, SOL_LOCAL, LOCAL_PEERTOKEN, &token, &tokenSize) == 0,
              Int(pidSize) == MemoryLayout<pid_t>.size,
              Int(tokenSize) == token.count * MemoryLayout<UInt32>.size else { throw ClientError.invalidProof }
        return try identity(uid: uid, gid: gid, pid: pid, token: token)
    }

    static func identity(uid: uid_t, gid: gid_t, pid: pid_t, token: [UInt32]) throws -> Self {
        guard uid == 0, gid == 0, pid > 1, token.count == 8,
              token[1] == uid, token[2] == gid, token[5] == UInt32(pid), token[7] != 0 else {
            throw ClientError.invalidProof
        }
        return Self(audit: token.withUnsafeBytes { Data($0) })
    }

    func verify(_ descriptor: Int32) throws {
        try Self.requireProtectedExecutable()
        guard try Self.read(descriptor) == self else { throw ClientError.invalidProof }
        try MacPairingSignature.verify(audit: audit, executable: Self.executable)
        guard try Self.read(descriptor) == self else { throw ClientError.invalidProof }
    }

    static func address(_ address: inout sockaddr_un, size: inout socklen_t) throws {
        let name = Array(socket.utf8) + [0]
        guard let start = MemoryLayout<sockaddr_un>.offset(of: \.sun_path),
              name.count <= MemoryLayout.size(ofValue: address.sun_path) else { throw ClientError.invalidProof }
        size = socklen_t(start + name.count)
        address.sun_len = UInt8(size)
        address.sun_family = UInt8(AF_UNIX)
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: name) }
    }

    static func requireProtectedSocket() throws {
        try requireProtectedExecutable()
        guard geteuid() != 0 else { throw ClientError.invalidProof }
        try requirePath(socket, type: S_IFSOCK, owner: geteuid(), mask: 0o7777, expected: 0o600)
    }

    private static func requireProtectedExecutable() throws {
        for path in ["/", "/Library", directory] { try requirePath(path, type: S_IFDIR, owner: 0, mask: 0o022) }
        try requirePath(executable, type: S_IFREG, owner: 0, mask: 0o022)
    }

    private static func requirePath(_ path: String, type: mode_t, owner: uid_t, mask: mode_t,
                                    expected: mode_t = 0) throws {
        var info = stat()
        guard lstat(path, &info) == 0, info.st_mode & S_IFMT == type, info.st_uid == owner,
              info.st_mode & mask == expected else {
            throw ClientError.invalidProof
        }
        if let acl = acl_get_link_np(path, ACL_TYPE_EXTENDED) {
            acl_free(UnsafeMutableRawPointer(acl))
            throw ClientError.invalidProof
        }
        guard errno == ENOENT else { throw ClientError.invalidProof }
    }
}

private enum MacPairingSignature {
    static func verify(audit: Data, executable: String) throws {
        let flags = SecCSFlags(rawValue: 0)
        let strict = SecCSFlags(rawValue: UInt32(kSecCSStrictValidate))
        let identity = #"identifier "org.checklist.app.cli" and anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "M97PTQ2G59""#
        let attributes = [kSecGuestAttributeAudit as String: audit] as CFDictionary
        var requirement: SecRequirement?
        var guest: SecCode?
        var active: SecStaticCode?
        var disk: SecStaticCode?
        var path: CFURL?
        let expected = URL(fileURLWithPath: executable) as CFURL
        guard SecRequirementCreateWithString(identity as CFString, flags, &requirement) == errSecSuccess,
              let requirement, SecCodeCopyGuestWithAttributes(nil, attributes, flags, &guest) == errSecSuccess,
              let guest, SecCodeCheckValidity(guest, flags, requirement) == errSecSuccess,
              SecCodeCopyStaticCode(guest, flags, &active) == errSecSuccess, let active,
              SecCodeCopyPath(active, flags, &path) == errSecSuccess, (path as URL?)?.path == executable,
              SecStaticCodeCreateWithPath(expected, flags, &disk) == errSecSuccess, let disk,
              SecStaticCodeCheckValidity(disk, strict, requirement) == errSecSuccess,
              try hash(active) == hash(disk) else { throw ClientError.invalidProof }
    }

    private static func hash(_ code: SecStaticCode) throws -> Data {
        var information: CFDictionary?
        let flags = SecCSFlags(rawValue: UInt32(kSecCSSigningInformation))
        guard SecCodeCopySigningInformation(code, flags, &information) == errSecSuccess,
              let fields = information as? [String: Any],
              let hash = fields[kSecCodeInfoUnique as String] as? Data, hash.count == 20 else {
            throw ClientError.invalidProof
        }
        return hash
    }
}
