@testable import ChecklistFileReferences
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import os
import XCTest

final class FileReferenceCommandTests: XCTestCase {
    private let canaryPath = "/Users/owner/CANARY_MAC_HOST_WORKSPACE_926/sub/deploy.pub"
    private let digest = String(repeating: "b", count: 64)
    private let updatedDigest = String(repeating: "c", count: 64)
    private let rootRef = "00000000-0000-4000-8000-000000000010"
    private let localRef = "00000000-0000-4000-8000-000000000020"
    private let validSig = Data(repeating: 5, count: 64).base64EncodedString()
        .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")

    private struct StubSigner: FileProofSigning {
        let result: @Sendable (FileProofSignInput) throws -> SignedMachineProof
        func signReference(_ input: FileProofSignInput) async throws -> SignedMachineProof {
            try input.validate()
            return try result(input)
        }
    }

    func testSaveAndRelinkBindAdmissionProofWithZeroHostPathOnWire() async throws {
        let captured = try await runWithFixture(expiresAt: 1_766_800_045) { service, target in
            let reqCtx = ReferenceRequestContext(requestID: "r1", expectedRevision: 1, formRevision: 2, fileRequestID: "f1")
            let saved = try await service.save(.init(target: target, request: reqCtx)) {}
            XCTAssertEqual(saved.attachmentID, "att-ref-1")
            XCTAssertEqual(saved.revision, 1)
            XCTAssertEqual(saved.sha256, digest)

            let relinked = try await service.relink(.init(
                target: target, request: reqCtx, relink: .init(attachmentID: "att-ref-1", expectedRevision: 1)
            )) {}
            XCTAssertEqual(relinked.attachmentID, "att-ref-1")
            XCTAssertEqual(relinked.revision, 2)
            XCTAssertEqual(relinked.sha256, updatedDigest)
        }
        XCTAssertEqual(captured.count, 2)
        for body in captured {
            XCTAssertFalse(body.contains("CANARY_MAC_HOST_WORKSPACE_926"))
            XCTAssertFalse(body.contains("/Users/owner"))
            XCTAssertTrue(body.contains("\"machine_proof\""))
        }
        XCTAssertTrue(captured[1].contains("\"expected_revision\":1"))
    }

    func testExpiredSignerProofRefusesBeforeSendingCommand() async throws {
        let captured = try await runWithFixture(expiresAt: 1_766_800_061) { service, target in
            do {
                _ = try await service.save(.init(target: target)) {}
                XCTFail("Expected > 60s proof to be refused")
            } catch let error as FileReferenceError {
                XCTAssertEqual(error, .proofExpired)
            }
        }
        XCTAssertTrue(captured.isEmpty)
    }

    func testCommittedMetadataRejectsMismatchedTaskID() throws {
        let binding = try WorkspaceBinding(
            revision: 3, label: "Mac Workspace",
            machine: .init(id: "machine-1", generation: 2, grantGeneration: 1),
            root: .init(ref: rootRef, fingerprint: digest)
        )
        let spec = FileReferenceService.SaveSpec(
            target: .init(projectID: "p", taskID: "t", expectedTicketRevision: 4, kind: .file, url: URL(fileURLWithPath: canaryPath))
        )
        let proof = SignedMachineProof(
            file: ProofFileMetadata(localRef: localRef, kind: .file, name: "deploy.pub", size: 1024, sha256: digest),
            machineProof: MachineProofPayload(machine: binding.machine, expiresAt: 1_766_800_045, signature: validSig)
        )
        let wrongTask = WatchValue.object([
            "id": .string("att-1"), "project_id": .string("p"), "task_id": .string("other-task"),
            "revision": .integer(1), "mode": .string("external_reference"), "name": .string("deploy.pub"),
            "size": .integer(1024), "sha256": .string(digest), "kind": .string("file"),
            "workspace_revision": .integer(3), "machine_id": .string("machine-1"),
            "root_ref": .string(rootRef), "local_ref": .string(localRef),
        ])
        XCTAssertThrowsError(try FileReferenceService.validateCommitted(wrongTask, spec: spec, binding: binding, proof: proof))
    }

    func testBindAdmissionRefusesMutatedBodyFlagsAndPathArguments() async throws {
        let bodies = OSAllocatedUnfairLock<[String]>(initialState: [])
        let (server, client, stream) = try await startReferenceFixture(bodies: bodies)
        defer { stream.cancel(); Task { await client.close() }; server.close() }
        let base = OwnerIntent(
            method: FileReferenceService.saveMethod,
            target: DraftScope(projectID: "p", form: "mut-check"),
            arguments: Data(#"{"project_id":"p"}"#.utf8),
            bodyFields: .init(projectID: true)
        )
        let badBinder: @Sendable (OwnerIntent, String, String, InstallationScope) async throws -> OwnerIntent = { intent, _, _, _ in
            OwnerIntent(
                method: intent.method, target: intent.target, arguments: intent.arguments,
                pathArgumentNames: ["task_id"], bodyFields: .init(commandID: true, projectID: true)
            )
        }
        do {
            _ = try await ChecklistClient.$bindAdmission.withValue(badBinder) {
                try await client.sendOwnerCommand(base) {}
            }
            XCTFail("Expected mutated bindAdmission intent to be refused")
        } catch let error as ClientError {
            XCTAssertEqual(error, .invalidRequest)
        }
        XCTAssertTrue(bodies.withLock { $0 }.isEmpty)
    }

    private func runWithFixture(
        expiresAt: Int64,
        operation: (FileReferenceService, FileProofSignInput.Target) async throws -> Void
    ) async throws -> [String] {
        let fixedNow = Date(timeIntervalSince1970: 1_766_800_000)
        let bodies = OSAllocatedUnfairLock<[String]>(initialState: [])
        let (server, client, stream) = try await startReferenceFixture(bodies: bodies)
        defer { stream.cancel(); Task { await client.close() }; server.close() }
        let service = FileReferenceService(client: client, signer: makeSigner(expiresAt: expiresAt), now: { fixedNow })
        let target = FileProofSignInput.Target(
            projectID: "p", taskID: "t", expectedTicketRevision: 4, kind: .file, url: URL(fileURLWithPath: canaryPath)
        )
        try await operation(service, target)
        return bodies.withLock { $0 }
    }

    private func makeSigner(expiresAt: Int64) -> StubSigner {
        StubSigner { [localRef, digest, updatedDigest, validSig] input in
            let currentDigest = input.context.relink == nil ? digest : updatedDigest
            return SignedMachineProof(
                file: ProofFileMetadata(localRef: localRef, kind: input.target.kind, name: "deploy.pub", size: 1024, sha256: currentDigest),
                machineProof: MachineProofPayload(machine: input.binding.machine, expiresAt: expiresAt, signature: validSig)
            )
        }
    }

    private func startReferenceFixture(
        bodies: OSAllocatedUnfairLock<[String]>
    ) async throws -> (LoopbackHTTPS, ChecklistClient, Task<Void, any Error>) {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let client = server.client(storage: MemoryVault(), device: device)
        let revisionBox = OSAllocatedUnfairLock<Int64>(initialState: 1)
        installRoutes(on: server, service: service, bodies: bodies, revisionBox: revisionBox)
        _ = try await client.probe()
        device.permit(10)
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let phases = Record<StreamStatus>()
        let stream = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = phases.add($0) }) }
        let deadline = ContinuousClock.now + .seconds(5)
        while !phases.values.contains(.current) && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        return (server, client, stream)
    }

    private func installRoutes(
        on server: LoopbackHTTPS, service: ScriptedService,
        bodies: OSAllocatedUnfairLock<[String]>, revisionBox: OSAllocatedUnfairLock<Int64>
    ) {
        let rootRef = self.rootRef, rootDigest = self.digest
        service.install(on: server) { request, reply in
            if request.method == "POST", request.path == "/v1/command-admissions" {
                reply.json(["command_id": UUID().uuidString.lowercased(),
                            "command_admission": "v1." + ScriptedService.randomSecret()],
                           headers: ["Cache-Control": "no-store"])
                return true
            }
            if request.method == "GET", request.path == "/v1/projects/p/settings" {
                OwnerFixture.respond(reply, data: [
                    "id": "p",
                    "workspace_binding": [
                        "revision": 3, "label": "Mac Workspace", "machine_id": "machine-1",
                        "machine_generation": 2, "machine_grant_generation": 1,
                        "root_ref": rootRef, "root_fingerprint": rootDigest,
                    ],
                ])
                return true
            }
            return Self.handleSave(request, reply: reply, service: service, state: (rootRef, bodies, revisionBox))
        }
    }

    private static func handleSave(
        _ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService,
        state: (rootRef: String, bodies: OSAllocatedUnfairLock<[String]>, revisionBox: OSAllocatedUnfairLock<Int64>)
    ) -> Bool {
        guard request.method == "POST", request.path == "/v1/commands/attachment_reference_save" else { return false }
        state.bodies.withLock { $0.append(String(decoding: request.body, as: UTF8.self)) }
        guard let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
              let file = parsed["file"] as? [String: Any] else { return false }
        let isNew = parsed["attachment_id"] == nil
        let rev = state.revisionBox.withLock { value -> Int64 in
            let next = isNew ? 1 : value + 1
            value = next
            return next
        }
        OwnerFixture.accept(request, using: service, reply, data: [
            "id": parsed["attachment_id"] ?? "att-ref-1", "project_id": "p", "task_id": "t",
            "revision": rev, "mode": "external_reference", "name": file["name"] ?? "", "size": file["size"] ?? 0,
            "sha256": file["sha256"] ?? "", "kind": file["kind"] ?? "file", "workspace_revision": 3,
            "machine_id": "machine-1", "root_ref": state.rootRef, "local_ref": file["local_ref"] ?? "",
        ])
        return true
    }
}
