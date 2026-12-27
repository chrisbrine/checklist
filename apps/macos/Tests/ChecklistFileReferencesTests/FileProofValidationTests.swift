@testable import ChecklistFileReferences
@testable import ChecklistTransport
import Foundation
import XCTest

final class FileProofValidationTests: XCTestCase {
    private let digest = String(repeating: "a", count: 64)
    private let validSig = Data(repeating: 7, count: 64).base64EncodedString()
        .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    private let validAdmission = "v1." + Data(repeating: 9, count: 32).base64EncodedString()
        .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")

    private func binding() throws -> WorkspaceBinding {
        try WorkspaceBinding(
            revision: 3, label: "Mac Workspace",
            machine: .init(id: "machine-1", generation: 2, grantGeneration: 1),
            root: .init(ref: "00000000-0000-4000-8000-000000000010", fingerprint: digest)
        )
    }

    private func scope() throws -> InstallationScope {
        InstallationScope(
            origin: try ServerOrigin("https://checklist.example.test"),
            serverID: "00000000-0000-4000-8000-000000000001",
            incarnation: "00000000-0000-4000-8000-000000000002",
            authorityEpoch: "1", issuer: "owner-1", issuerGeneration: "1"
        )
    }

    func testSignedProofAccepts1To60SecondsAndRefusesExpiredOrOverLimit() throws {
        let now = Date(timeIntervalSince1970: 1_766_800_000)
        let ws = try binding()
        for ttl in [Int64(1), 45, 60] {
            XCTAssertNoThrow(try makeProof(expiresAt: 1_766_800_000 + ttl).validate(against: ws, expectedKind: .file, now: now))
        }
        for badTTL in [Int64(-5), 0, 61, 120] {
            let proof = makeProof(expiresAt: 1_766_800_000 + badTTL)
            XCTAssertThrowsError(try proof.validate(against: ws, expectedKind: .file, now: now)) { error in
                XCTAssertEqual(error as? FileReferenceError, .proofExpired)
            }
        }
    }

    func testSignedProofRefusesPathCharactersWrongMachineAndWrongKind() throws {
        let now = Date(timeIntervalSince1970: 1_766_800_000)
        let ws = try binding()
        for badName in ["", ".", "..", "sub/file.txt", "sub\\file.txt", "bad\u{0000}name", String(repeating: "a", count: 201)] {
            XCTAssertThrowsError(try makeProof(expiresAt: 1_766_800_045, name: badName).validate(against: ws, expectedKind: .file, now: now))
        }
        let wrongMachine = SignedMachineProof(
            file: makeProof(expiresAt: 1_766_800_045).file,
            machineProof: MachineProofPayload(
                machine: .init(id: "other-machine", generation: 2, grantGeneration: 1),
                expiresAt: 1_766_800_045, signature: validSig
            )
        )
        XCTAssertThrowsError(try wrongMachine.validate(against: ws, expectedKind: .file, now: now))
        XCTAssertThrowsError(try makeProof(expiresAt: 1_766_800_045, kind: .directory).validate(against: ws, expectedKind: .file, now: now))
    }

    func testSignInputRefusesBadTTLBadAdmissionAndUnboundDirectory() throws {
        let ws = try binding(), sc = try scope()
        let url = URL(fileURLWithPath: "/Users/owner/work/deploy.pub")
        let req = ReferenceRequestContext(requestID: "r1", expectedRevision: 1, formRevision: 1, fileRequestID: "f1")
        let cmd = "00000000-0000-4000-8000-000000000099"

        let good = FileProofSignInput(
            scope: sc, target: .init(projectID: "p", taskID: "t", expectedTicketRevision: 1, kind: .directory, url: url),
            binding: ws, admission: .init(commandID: cmd, token: validAdmission, ttlSeconds: 45), context: (nil, req)
        )
        XCTAssertNoThrow(try good.validate())

        let overTTL = FileProofSignInput(
            scope: sc, target: .init(projectID: "p", taskID: "t", expectedTicketRevision: 1, kind: .file, url: url),
            binding: ws, admission: .init(commandID: cmd, token: validAdmission, ttlSeconds: 61), context: (nil, req)
        )
        XCTAssertThrowsError(try overTTL.validate()) { XCTAssertEqual($0 as? FileReferenceError, .proofExpired) }

        let dirNoRequest = FileProofSignInput(
            scope: sc, target: .init(projectID: "p", taskID: "t", expectedTicketRevision: 1, kind: .directory, url: url),
            binding: ws, admission: .init(commandID: cmd, token: validAdmission, ttlSeconds: 45), context: (nil, nil)
        )
        XCTAssertThrowsError(try dirNoRequest.validate()) { XCTAssertEqual($0 as? FileReferenceError, .unsupportedKind) }

        let badAdmission = FileProofSignInput(
            scope: sc, target: .init(projectID: "p", taskID: "t", expectedTicketRevision: 1, kind: .file, url: url),
            binding: ws, admission: .init(commandID: cmd, token: "raw-no-prefix", ttlSeconds: 45), context: (nil, req)
        )
        XCTAssertThrowsError(try badAdmission.validate())
    }

    func testHostErrorCodesMapToSafePathFreeMessages() {
        for (code, expected) in [
            ("FILE_OUTSIDE_WORKSPACE", FileReferenceError.outsideWorkspace),
            ("SYMLINK_ESCAPE_REFUSED", .symlinkEscape),
            ("WORKSPACE_ROOT_MISMATCH", .workspaceRootMismatch),
            ("FILE_CHANGED", .fileChanged),
            ("FILE_MISSING", .fileMissing),
            ("PROOF_EXPIRED", .proofExpired),
            ("REVISION_CONFLICT", .revisionConflict),
        ] {
            let err = FileReferenceError.fromHostCode(code)
            XCTAssertEqual(err, expected)
            XCTAssertFalse(err.userMessage.contains("/"))
        }
    }

    func testHostSocketRefusesEmbeddedNewlinesOversizedFramesAndExpiredDeadlines() throws {
        XCTAssertNoThrow(try FileProofHostSocket.validateOutboundFrame(Data("{\"ok\":true}".utf8)))
        for bad in [Data(), Data("{\"a\":1}\n{\"b\":2}".utf8), Data(repeating: 65, count: FileProofHostSocket.maxFrameBytes + 1)] {
            XCTAssertThrowsError(try FileProofHostSocket.validateOutboundFrame(bad)) { error in
                XCTAssertEqual(error as? FileReferenceError, .invalidProof)
            }
        }
        let now = Date(timeIntervalSince1970: 1_766_800_000)
        XCTAssertEqual(try FileProofHostSocket.pollTimeoutMillis(until: now.addingTimeInterval(2.5), now: now), 2500)
        for expired in [now, now.addingTimeInterval(-1)] {
            XCTAssertThrowsError(try FileProofHostSocket.pollTimeoutMillis(until: expired, now: now)) { error in
                XCTAssertEqual(error as? FileReferenceError, .machineHostUnavailable)
            }
        }
    }

    private func makeProof(
        expiresAt: Int64, name: String = "deploy.pub", kind: LocalReferenceKind = .file
    ) -> SignedMachineProof {
        SignedMachineProof(
            file: ProofFileMetadata(
                localRef: "00000000-0000-4000-8000-000000000020", kind: kind,
                name: name, size: 1024, sha256: digest
            ),
            machineProof: MachineProofPayload(
                machine: .init(id: "machine-1", generation: 2, grantGeneration: 1),
                expiresAt: expiresAt, signature: validSig
            )
        )
    }
}
