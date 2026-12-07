import ChecklistTransport
import Darwin
import Foundation

struct MachineApprovalChannel {
    private static let maximumFrameBytes = 16 * 1024
    private let descriptor: Int32

    init(descriptor: Int32) throws {
        var address = sockaddr()
        var addressSize = socklen_t(MemoryLayout<sockaddr>.size)
        var type: Int32 = 0
        var typeSize = socklen_t(MemoryLayout<Int32>.size)
        var peerUID: uid_t = 0
        var peerGID: gid_t = 0
        var peerPID: pid_t = 0
        var pidSize = socklen_t(MemoryLayout<pid_t>.size)
        guard getsockname(descriptor, &address, &addressSize) == 0, address.sa_family == AF_UNIX,
              getsockopt(descriptor, SOL_SOCKET, SO_TYPE, &type, &typeSize) == 0, type == SOCK_STREAM,
              getpeereid(descriptor, &peerUID, &peerGID) == 0, peerUID == geteuid(),
              getsockopt(descriptor, SOL_LOCAL, LOCAL_PEERPID, &peerPID, &pidSize) == 0, peerPID == getppid() else {
            throw ClientError.invalidRequest
        }
        var noSignal: Int32 = 1
        var timeout = timeval(tv_sec: 10, tv_usec: 0)
        let timeoutSize = socklen_t(MemoryLayout<timeval>.size)
        guard setsockopt(descriptor, SOL_SOCKET, SO_NOSIGPIPE, &noSignal, typeSize) == 0,
              setsockopt(descriptor, SOL_SOCKET, SO_RCVTIMEO, &timeout, timeoutSize) == 0,
              setsockopt(descriptor, SOL_SOCKET, SO_SNDTIMEO, &timeout, timeoutSize) == 0 else {
            throw ClientError.invalidRequest
        }
        self.descriptor = descriptor
    }

    func readFrame() throws -> Data {
        try Self.readFrame(descriptor: descriptor, limit: Self.maximumFrameBytes, seconds: 10)
    }

    static func readMacPairingIntent(descriptor: Int32 = STDIN_FILENO) throws -> Data {
        try readFrame(descriptor: descriptor, limit: 64 * 1024, seconds: 10)
    }

    static func openMacPairing() throws -> MacPairingChannel { try MacPairingChannel.connect() }

    static func readFrame(descriptor: Int32, limit: Int, seconds: Int) throws -> Data {
        let expires = ContinuousClock.now.advanced(by: .seconds(seconds))
        var frame = Data()
        var buffer = [UInt8](repeating: 0, count: min(4096, limit))
        while frame.count < limit {
            try waitForInput(descriptor, until: expires)
            let count = Darwin.read(descriptor, &buffer, buffer.count)
            guard count > 0, frame.count + count <= limit else { throw ClientError.invalidRequest }
            frame.append(contentsOf: buffer.prefix(count))
            if let end = frame.firstIndex(of: 10) {
                guard end == frame.count - 1 else { throw ClientError.invalidRequest }
                return Data(frame.dropLast())
            }
        }
        throw ClientError.invalidRequest
    }

    private static func waitForInput(_ descriptor: Int32, until expires: ContinuousClock.Instant) throws {
        let remaining = ContinuousClock.now.duration(to: expires).components
        let milliseconds = remaining.seconds * 1_000 + remaining.attoseconds / 1_000_000_000_000_000
        var entry = pollfd(fd: descriptor, events: Int16(POLLIN), revents: 0)
        guard milliseconds > 0, poll(&entry, 1, Int32(clamping: milliseconds)) > 0,
              entry.revents & Int16(POLLIN | POLLHUP) != 0 else { throw ClientError.invalidRequest }
    }

    func sendFrame(_ value: some Encodable) throws {
        var frame = try JSONEncoder().encode(value)
        frame.append(10)
        let channel = FileHandle(fileDescriptor: descriptor, closeOnDealloc: false)
        try channel.write(contentsOf: frame)
    }
}
