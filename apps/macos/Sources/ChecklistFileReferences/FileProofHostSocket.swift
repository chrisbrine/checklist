import Darwin
import Foundation
import Security

/// Authenticated Unix-socket client for `/Library/ChecklistMachine/file-proof.sock`.
/// Verifies root directory permissions, extended ACL absence, peer socket address,
/// kernel audit token, and live Developer ID Hardened Runtime signature of
/// `/Library/ChecklistMachine/checklist`.
struct FileProofHostSocket {
    static let rootDirectory = "/Library/ChecklistMachine"
    static let socketPath = rootDirectory + "/file-proof.sock"
    static let cliExecutable = rootDirectory + "/checklist"
    static let maxFrameBytes = 64 * 1024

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

    static func validateOutboundFrame(_ frame: Data) throws {
        guard !frame.isEmpty, frame.count <= maxFrameBytes, !frame.contains(10) else {
            throw FileReferenceError.invalidProof
        }
    }

    static func exchange(_ frame: Data, timeoutSeconds: Int = 15) throws -> Data {
        try validateOutboundFrame(frame)
        try verifyProtectedPaths()
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw FileReferenceError.machineHostUnavailable }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        try configureSocket(fd)
        try connectSocket(fd)
        try verifyProtectedPaths()
        try verifyPeerSocketPath(fd)
        let audit = try verifyRootPeer(fd)
        try sendFrame(frame, handle: handle, fd: fd)
        let reply = try receiveFrame(fd: fd, timeoutSeconds: timeoutSeconds)
        try verifyPeerSocketPath(fd)
        guard try readRootAuditToken(fd) == audit else { throw FileReferenceError.invalidProof }
        return reply
    }

    private static func configureSocket(_ fd: Int32) throws {
        var noSigPipe = Int32(1)
        var sendTimeout = timeval(tv_sec: 5, tv_usec: 0)
        let flagsOK = fcntl(fd, F_SETFD, FD_CLOEXEC) == 0 && fcntl(fd, F_SETFL, O_NONBLOCK) == 0
        let optsOK = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size)) == 0
            && setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &sendTimeout, socklen_t(MemoryLayout<timeval>.size)) == 0
        guard flagsOK && optsOK else { throw FileReferenceError.machineHostUnavailable }
    }

    private static func connectSocket(_ fd: Int32) throws {
        var addr = sockaddr_un()
        let pathBytes = Array(socketPath.utf8) + [0]
        guard let offset = MemoryLayout<sockaddr_un>.offset(of: \.sun_path),
              pathBytes.count <= MemoryLayout.size(ofValue: addr.sun_path) else {
            throw FileReferenceError.invalidProof
        }
        let length = socklen_t(offset + pathBytes.count)
        addr.sun_len = UInt8(length)
        addr.sun_family = UInt8(AF_UNIX)
        withUnsafeMutableBytes(of: &addr.sun_path) { $0.copyBytes(from: pathBytes) }
        let status = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.connect(fd, $0, length) }
        }
        guard status == 0, fcntl(fd, F_SETFL, 0) == 0 else { throw FileReferenceError.machineHostUnavailable }
    }

    private static func verifyPeerSocketPath(_ fd: Int32) throws {
        var addr = sockaddr_un()
        var size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let status = withUnsafeMutablePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.getpeername(fd, $0, &size) }
        }
        let name = withUnsafeBytes(of: &addr.sun_path) {
            String(bytes: $0.prefix(while: { $0 != 0 }), encoding: .utf8)
        }
        guard status == 0, addr.sun_family == UInt8(AF_UNIX), name == socketPath else {
            throw FileReferenceError.invalidProof
        }
    }

    private static func sendFrame(_ frame: Data, handle: FileHandle, fd: Int32) throws {
        var wire = frame
        wire.append(10)
        do {
            try handle.write(contentsOf: wire)
        } catch {
            throw FileReferenceError.machineHostUnavailable
        }
        guard shutdown(fd, SHUT_WR) == 0 else { throw FileReferenceError.machineHostUnavailable }
    }

    private static func receiveFrame(fd: Int32, timeoutSeconds: Int) throws -> Data {
        let deadline = Date().addingTimeInterval(TimeInterval(timeoutSeconds))
        var buffer = Data()
        var chunk = [UInt8](repeating: 0, count: 4096)
        while true {
            let remainingMillis = try pollTimeoutMillis(until: deadline)
            var pfd = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            let ready = Darwin.poll(&pfd, 1, remainingMillis)
            guard ready > 0 else { throw FileReferenceError.machineHostUnavailable }
            let count = Darwin.read(fd, &chunk, chunk.count)
            if count == 0 { break }
            guard count > 0 else { throw FileReferenceError.machineHostUnavailable }
            buffer.append(contentsOf: chunk[..<count])
            guard buffer.count <= maxFrameBytes + 1 else { throw FileReferenceError.invalidProof }
            if let newline = buffer.firstIndex(of: 10) {
                guard newline == buffer.count - 1 else { throw FileReferenceError.invalidProof }
                return Data(buffer[..<newline])
            }
        }
        throw FileReferenceError.machineHostUnavailable
    }

    static func pollTimeoutMillis(until deadline: Date, now: Date = Date()) throws -> Int32 {
        let remainingSeconds = deadline.timeIntervalSince(now)
        guard remainingSeconds > 0 else { throw FileReferenceError.machineHostUnavailable }
        let millis = Int64(ceil(remainingSeconds * 1000))
        return Int32(min(Int64(Int32.max), max(1, millis)))
    }

    private static func verifyProtectedPaths() throws {
        guard geteuid() != 0 else { throw FileReferenceError.invalidProof }
        for dir in ["/", "/Library", rootDirectory] {
            try checkNode(dir, kind: S_IFDIR, owner: 0, mask: 0o022, expected: 0)
        }
        try checkNode(cliExecutable, kind: S_IFREG, owner: 0, mask: 0o022, expected: 0)
        try checkNode(socketPath, kind: S_IFSOCK, owner: geteuid(), mask: 0o7777, expected: 0o600)
    }

    private static func checkNode(_ path: String, kind: mode_t, owner: uid_t, mask: mode_t, expected: mode_t) throws {
        var st = stat()
        guard lstat(path, &st) == 0, (st.st_mode & S_IFMT) == kind,
              st.st_uid == owner, (st.st_mode & mask) == expected else {
            throw FileReferenceError.machineHostUnavailable
        }
        if let acl = acl_get_link_np(path, ACL_TYPE_EXTENDED) {
            acl_free(UnsafeMutableRawPointer(acl))
            throw FileReferenceError.invalidProof
        }
        guard errno == ENOENT else { throw FileReferenceError.invalidProof }
    }

    private static func verifyRootPeer(_ fd: Int32) throws -> Data {
        let token = try readRootAuditToken(fd)
        try verifyCLISignature(auditToken: token)
        guard try readRootAuditToken(fd) == token else { throw FileReferenceError.invalidProof }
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
            throw FileReferenceError.invalidProof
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
            throw FileReferenceError.invalidProof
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
            throw FileReferenceError.invalidProof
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
            throw FileReferenceError.invalidProof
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
            throw FileReferenceError.invalidProof
        }
    }

    private static func signingInfo(_ code: SecStaticCode, flags: SecCSFlags) throws -> [String: Any] {
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(code, flags, &info) == errSecSuccess,
              let dict = info as? [String: Any] else {
            throw FileReferenceError.invalidProof
        }
        return dict
    }

    private static func cdHash(_ code: SecStaticCode) throws -> Data {
        let dict = try signingInfo(code, flags: SecCSFlags(rawValue: UInt32(kSecCSSigningInformation)))
        guard let digest = dict[kSecCodeInfoUnique as String] as? Data, digest.count == 20 else {
            throw FileReferenceError.invalidProof
        }
        return digest
    }
}
