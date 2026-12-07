import ChecklistTransport
import Darwin
import Foundation

final class MacPairingChannel {
    enum Failure: Error, Equatable { case uncertain }

    private static let maximumFrameBytes = 1024
    private let socket: FileHandle
    private let verifyPeer: () throws -> Void
    private var sent = false

    static func connect() throws -> MacPairingChannel {
        try MacPairingPeer.requireProtectedSocket()
        let descriptor = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard descriptor >= 0 else { throw ClientError.invalidProof }
        let socket = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        try configure(descriptor)
        var address = sockaddr_un()
        var size = socklen_t(0)
        try MacPairingPeer.address(&address, size: &size)
        let connected = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.connect(descriptor, $0, size) }
        }
        guard connected == 0, fcntl(descriptor, F_SETFL, 0) == 0 else { throw ClientError.invalidProof }
        let peer = try MacPairingPeer.read(descriptor)
        try peer.verify(descriptor)
        return MacPairingChannel(socket: socket, verifyPeer: { try peer.verify(descriptor) })
    }

    init(socket: FileHandle, verifyPeer: @escaping () throws -> Void) {
        self.socket = socket
        self.verifyPeer = verifyPeer
    }

    func pair(approvalID: String, code: String) throws {
        guard !sent, let id = UUID(uuidString: approvalID), id.uuidString.lowercased() == approvalID,
              approvalID != "00000000-0000-0000-0000-000000000000",
              Self.validCode(code) else { throw ClientError.invalidRequest }
        var frame = try JSONEncoder().encode(Approval(approval_id: approvalID, code: code))
        frame.append(10)
        guard frame.count <= Self.maximumFrameBytes else { throw ClientError.invalidRequest }
        try verifyPeer()
        sent = true
        try exchange(frame)
    }

    private func exchange(_ frame: Data) throws {
        do {
            let descriptor = socket.fileDescriptor
            try socket.write(contentsOf: frame)
            guard shutdown(descriptor, SHUT_WR) == 0 else { throw Failure.uncertain }
            let ack = try MachineApprovalChannel.readFrame(descriptor: descriptor, limit: Self.maximumFrameBytes, seconds: 30)
            guard ack == Data(#"{"paired":true}"#.utf8) else { throw Failure.uncertain }
        } catch { throw Failure.uncertain }
    }

    private static func configure(_ descriptor: Int32) throws {
        var noSignal = Int32(1)
        var timeout = timeval(tv_sec: 5, tv_usec: 0)
        guard fcntl(descriptor, F_SETFD, FD_CLOEXEC) == 0, fcntl(descriptor, F_SETFL, O_NONBLOCK) == 0,
              setsockopt(descriptor, SOL_SOCKET, SO_NOSIGPIPE, &noSignal, socklen_t(MemoryLayout<Int32>.size)) == 0,
              setsockopt(descriptor, SOL_SOCKET, SO_SNDTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size)) == 0 else {
            throw ClientError.invalidProof
        }
    }

    private static func validCode(_ code: String) -> Bool {
        code.utf8.count == 43 && code.utf8.allSatisfy {
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 45 || $0 == 95
        }
    }

    private struct Approval: Encodable { let approval_id: String; let code: String }
}
