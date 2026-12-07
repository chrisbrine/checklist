import ChecklistTransport
import Darwin
import Foundation
import XCTest
@testable import ChecklistNativeHandoff

final class MacPairingChannelTests: XCTestCase {
    func testMacPairingRejectsWrongRootPeer() throws {
        let token: [UInt32] = [0, 0, 0, 0, 0, 200, 0, 12]
        XCTAssertNoThrow(try MacPairingPeer.identity(uid: 0, gid: 0, pid: 200, token: token))
        XCTAssertThrowsError(try MacPairingPeer.identity(uid: 501, gid: 0, pid: 200, token: token))
        XCTAssertThrowsError(try MacPairingPeer.identity(uid: 0, gid: 20, pid: 200, token: token))
        XCTAssertThrowsError(try MacPairingPeer.identity(uid: 0, gid: 0, pid: 201, token: token))
        XCTAssertThrowsError(try MacPairingPeer.identity(uid: 0, gid: 0, pid: 200, token: Array(token.dropLast()) + [0]))
    }

    func testMacPairingRejectsForwardedDescriptor() throws {
        let (app, forwarded) = try Self.testSocketPair()
        defer { try? forwarded.close() }
        XCTAssertThrowsError(try MacPairingPeer.read(app.fileDescriptor)) { error in
            XCTAssertEqual(error as? ClientError, .invalidProof)
        }
    }

    func testMacPairingPreservesUncertainReceiptAfterLostAcknowledgment() throws {
        let (app, root) = try Self.testSocketPair()
        let channel = MacPairingChannel(socket: app, verifyPeer: {})
        XCTAssertEqual(shutdown(root.fileDescriptor, SHUT_WR), 0)
        XCTAssertThrowsError(try channel.pair(approvalID: Self.approval, code: Self.code)) { error in
            XCTAssertEqual(error as? MacPairingChannel.Failure, .uncertain)
        }
        try Self.assertSingleApproval(root)
        XCTAssertThrowsError(try channel.pair(approvalID: Self.approval, code: Self.code)) { error in
            XCTAssertEqual(error as? ClientError, .invalidRequest)
        }
    }

    func testMacPairingAcceptsOnlyTheAffirmativeAcknowledgment() throws {
        for ack in [#"{"paired":true}"#, #"{"paired":false}"#, #"{"paired":true,"paired":false}"#] {
            let (app, root) = try Self.testSocketPair()
            let channel = MacPairingChannel(socket: app, verifyPeer: {})
            try root.write(contentsOf: Data((ack + "\n").utf8))
            if ack == #"{"paired":true}"# {
                XCTAssertNoThrow(try channel.pair(approvalID: Self.approval, code: Self.code))
            } else {
                XCTAssertThrowsError(try channel.pair(approvalID: Self.approval, code: Self.code)) { error in
                    XCTAssertEqual(error as? MacPairingChannel.Failure, .uncertain)
                }
            }
            try Self.assertSingleApproval(root)
        }
    }

    func testMacPairingReadsPublicIntentFromAPipe() throws {
        let input = Pipe()
        try input.fileHandleForWriting.write(contentsOf: Data("{}\n".utf8))
        try input.fileHandleForWriting.close()
        XCTAssertEqual(try MachineApprovalChannel.readMacPairingIntent(descriptor: input.fileHandleForReading.fileDescriptor),
                       Data("{}".utf8))
    }

    private static let approval = "d392a0b8-fa93-408d-84ea-d07d50bb22ee"
    private static let code = String(repeating: "A", count: 43)

    private static func testSocketPair() throws -> (FileHandle, FileHandle) {
        var descriptors = [Int32](repeating: -1, count: 2)
        guard socketpair(AF_UNIX, SOCK_STREAM, 0, &descriptors) == 0 else { throw ClientError.invalidRequest }
        return (FileHandle(fileDescriptor: descriptors[0], closeOnDealloc: true),
                FileHandle(fileDescriptor: descriptors[1], closeOnDealloc: true))
    }

    private static func assertSingleApproval(_ root: FileHandle) throws {
        let received = try MachineApprovalChannel.readFrame(descriptor: root.fileDescriptor, limit: 1024, seconds: 1)
        let fields = try XCTUnwrap(JSONSerialization.jsonObject(with: received) as? [String: String])
        XCTAssertEqual(fields, ["approval_id": approval, "code": code])
        var byte = UInt8(0)
        XCTAssertEqual(Darwin.read(root.fileDescriptor, &byte, 1), 0)
    }
}
