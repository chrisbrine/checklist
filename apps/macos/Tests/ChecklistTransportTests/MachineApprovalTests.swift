import Darwin
import Foundation
import XCTest
@testable import ChecklistTransport

final class MachineApprovalTests: XCTestCase {
    func testDispatchAndPrivatePeerFence() throws {
        XCTAssertTrue(MachineApprovalCommand.handles("--approve-machine"))
        XCTAssertFalse(MachineApprovalCommand.handles("--approve-machine-other"))
        let pipe = Pipe()
        XCTAssertThrowsError(try MachineApprovalChannel(descriptor: pipe.fileHandleForReading.fileDescriptor))
        var descriptors: [Int32] = [-1, -1]
        XCTAssertEqual(socketpair(AF_UNIX, SOCK_STREAM, 0, &descriptors), 0)
        defer { for descriptor in descriptors where descriptor >= 0 { close(descriptor) } }
        XCTAssertThrowsError(try MachineApprovalChannel(descriptor: descriptors[0]))
    }

    func testOnlyThePinnedIntentAndSingleScopeAreAccepted() throws {
        let value = Self.form()
        let input = try Self.encode(value)
        let approval = try MachineApprovalIntent(input, digest: input.sha256, epoch: "1")
        XCTAssertTrue(String(decoding: approval.approval.arguments, as: UTF8.self).contains("fixture-project"))
        XCTAssertEqual(approval.installation.origin.description, "https://checklist.example.test:8443")
        XCTAssertEqual(approval.approval.route, ["v1", "auth", "machines", "enrollments"])
        XCTAssertThrowsError(try MachineApprovalIntent(input, digest: String(repeating: "0", count: 64), epoch: "1"))
        try assertRefused(provider: ["claude", "codex"])
        try assertRefused(workspaceCount: 2)
        try assertRefused(binding: "desktop")
        try assertRefused(capabilities: ["work_claim", "work_claim"])
        let repeatedField = Data(#"{"origin":"https://wrong.invalid","origin":"https://right.invalid"}"#.utf8)
        XCTAssertThrowsError(try MachineApprovalIntent(repeatedField, digest: repeatedField.sha256, epoch: "1"))
    }

    func testSignedPermitFieldsMustMatchExactly() throws {
        let digest = String(repeating: "c", count: 64)
        let id = "00000000-0000-4000-8000-000000000007"
        let entry = ["id": id, "intent_sha256": digest, "owner_issuer": id, "authority_epoch": "1"]
        let key = "ChecklistMachineApprovalPermits"
        let permit = try MachineApprovalPermit.find(in: [key: [entry]], digest: digest, issuer: id, epoch: "1")
        XCTAssertEqual(permit.id, id)
        XCTAssertThrowsError(try MachineApprovalPermit.find(in: [:], digest: digest, issuer: id, epoch: "1"))
        XCTAssertThrowsError(try MachineApprovalPermit.find(in: [key: [entry, entry]], digest: digest, issuer: id, epoch: "1"))
        XCTAssertThrowsError(try MachineApprovalPermit.find(in: [key: [entry]], digest: digest, issuer: id, epoch: "2"))
    }

    func testPermitReservationIsAtomicAndAttemptJournalIsSeparate() throws {
        let base = MemoryVault()
        let storage = MachineApprovalStorage(underlying: base, permitID: "one")
        let other = MachineApprovalStorage(underlying: base, permitID: "two")
        let winners = Record<Bool>()
        let failures = Record<Bool>()
        DispatchQueue.concurrentPerform(iterations: 8) { _ in
            do { winners.add(try storage.reserve() == nil) }
            catch { failures.add(true) }
        }
        XCTAssertTrue(failures.values.isEmpty)
        XCTAssertEqual(winners.values.filter { $0 }.count, 1)
        let admission = Data(#"{"commands":[{"admission":{"command_id":"one"}}]}"#.utf8)
        let empty = Data(#"{"commands":[]}"#.utf8)
        try base.write(empty, to: "journal:fixture")
        try storage.write(admission, to: "journal:fixture")
        try other.write(empty, to: "journal:fixture")
        try storage.write(empty, to: "journal:fixture")
        XCTAssertEqual(try base.read("journal:fixture"), empty)
        XCTAssertEqual(try storage.read("journal:fixture"), admission)
        XCTAssertEqual(try other.read("journal:fixture"), empty)
        try storage.record(.unknown("command"))
        XCTAssertEqual(try storage.reserve(), .unknown("command"))
        try storage.record(.resolved("command", "succeeded"), replacing: .unknown("command"))
        XCTAssertEqual(try storage.reserve(), .resolved("command", "succeeded"))
        XCTAssertThrowsError(try storage.record(.issued("approval")))
    }

    func testOwnerSignsOnlyTheApprovedMachineAndProject() async throws {
        let fixture = try MachineApprovalFixture()
        defer { fixture.server.close() }
        let client = try await fixture.bind()
        let receipt = try await client.approveMachine(fixture.intent)
        XCTAssertEqual(receipt.approval_id, fixture.approvalID)
        XCTAssertEqual(receipt.code, fixture.handoff)
        XCTAssertEqual(receipt.intent_sha256, fixture.intent.digest)
        XCTAssertEqual(fixture.validSubmissions.values, [true])
        XCTAssertFalse(fixture.server.requests.contains { $0.path == "/v1/projects/fixture-project/taxonomy" })
        let admitted = try await client.pendingCommandIDs()
        XCTAssertEqual(admitted, [fixture.command])
        let observed = try await client.inspectMachineApprovalCommand(fixture.command)
        XCTAssertEqual(observed?.outcome, "succeeded")
        XCTAssertNil(observed?.pairingHandoff)
        let retained = try await client.pendingCommandIDs()
        XCTAssertEqual(retained, admitted)
        let scope = try await client.currentScope()
        let basis = [scope.origin.description, scope.serverID, scope.incarnation, scope.authorityEpoch,
                     scope.issuer, scope.issuerGeneration].joined(separator: "\n")
        let journal = try XCTUnwrap(fixture.storage.read("machine-approval:fixture:journal:\(Data(basis.utf8).sha256)"))
        XCTAssertNil(journal.range(of: Data(fixture.handoff.utf8)))
        await client.close()
    }

    func testChangedAuthorityCannotAdmitApproval() async throws {
        let fixture = try MachineApprovalFixture()
        defer { fixture.server.close() }
        let client = try await fixture.bind()
        let stale = try MachineApprovalIntent(fixture.input, digest: fixture.input.sha256, epoch: "2")
        do {
            _ = try await client.approveMachine(stale)
            XCTFail("Admitted the wrong authority epoch")
        } catch { XCTAssertEqual(error as? ClientError, .identityChanged) }
        XCTAssertFalse(fixture.server.requests.contains { $0.path == "/v1/command-admissions" })
        await client.close()
    }

    private func assertRefused(
        provider: [String] = ["codex"], workspaceCount: Int = 1, binding: String = "codex_cli",
        capabilities: [String] = ["work_claim"]
    ) throws {
        var value = Self.form()
        var body = try XCTUnwrap(value["body"] as? [String: Any])
        var machine = try XCTUnwrap(body["machine"] as? [String: Any])
        var workspace = try XCTUnwrap((machine["workspaces"] as? [[String: Any]])?.first)
        workspace["binding_scope"] = binding
        workspace["capabilities"] = capabilities
        machine["workspaces"] = Array(repeating: workspace, count: workspaceCount)
        machine["providers"] = provider
        body["machine"] = machine
        value["body"] = body
        let input = try Self.encode(value)
        XCTAssertThrowsError(try MachineApprovalIntent(input, digest: input.sha256, epoch: "1"))
    }

    static func form(installation: OwnerInstallation? = nil) -> [String: Any] {
        ["origin": installation?.origin.description ?? "https://checklist.example.test:8443",
         "installation": ["server_id": installation?.serverID ?? "00000000-0000-4000-8000-000000000001",
                          "incarnation": installation?.incarnation ?? "00000000-0000-4000-8000-000000000002"],
         "body": ["purpose": "machine_enroll",
                  "target": ["issuer_id": "fleet-codex-fixture", "purpose": "machine_attestation",
                             "fingerprint": String(repeating: "a", count: 64)],
                  "machine": ["providers": ["codex"], "workspaces": [["id": "fixture-workspace",
                    "project_id": "fixture-project", "root_ref": "fixture-root",
                    "root_fingerprint": String(repeating: "b", count: 64), "binding_scope": "codex_cli",
                    "permission": "write", "capabilities": ["work_claim"]]]]]]
    }

    static func encode(_ object: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes])
    }
}

private final class MachineApprovalFixture: Sendable {
    let server: LoopbackHTTPS
    let device = SoftwareDevice()
    let storage = MemoryVault()
    let validSubmissions = Record<Bool>()
    let approvalID = "00000000-0000-4000-8000-000000000008"
    let handoff = Data(repeating: 17, count: 32).base64URL
    let command = "00000000-0000-4000-8000-000000000009"
    let input: Data
    let intent: MachineApprovalIntent
    private let service: ScriptedService
    private let installation: OwnerInstallation

    init() throws {
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint,
                                  issuer: UUID().uuidString.lowercased())
        installation = OwnerInstallation(origin: server.directOrigin, serverID: service.serverID,
                                         incarnation: service.incarnation, authorityEpoch: "1")
        input = try MachineApprovalTests.encode(MachineApprovalTests.form(installation: installation))
        intent = try MachineApprovalIntent(input, digest: input.sha256, epoch: "1")
        let key = try device.publicKey(in: installation)
        _ = try OwnerDeviceStore(files: storage).prepare(installation, issuer: service.issuer, replacing: false) {
            .init(publicKey: key, sealedReference: Data())
        }
        try service.registerImportedKey(key)
        service.install(on: server) { [weak self] request, reply in self?.respond(request, reply) ?? false }
    }

    func bind() async throws -> ChecklistClient {
        let client = server.client(storage: MachineApprovalStorage(underlying: storage, permitID: "fixture"), device: device)
        device.permit(2)
        try await client.finishImportedOwner(installation: installation, issuer: service.issuer)
        return client
    }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch (request.method, request.path) {
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": command, "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/auth/machines/enrollments"):
            let expected = try? CanonicalJSON.encode(intent.approval.parts().wire)
            let signed = service.verifiesCommand(request)
            validSubmissions.add(signed && (try? CanonicalJSON.encode(request.body)) == expected)
            reply.json(["command_id": command, "command_outcome": "succeeded",
                        "data": ["approval_id": approvalID, "code": handoff]], headers: ["Cache-Control": "no-store"])
        case ("GET", "/v1/commands/\(command)"):
            reply.json(["command_id": command, "command_outcome": "succeeded",
                        "data": ["approval_id": approvalID]], headers: ["Cache-Control": "no-store"])
        default: return false
        }
        return true
    }
}
