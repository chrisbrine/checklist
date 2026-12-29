import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistNativeHandoff
@testable import ChecklistTransport

final class MachineApprovalMaintenanceTests: XCTestCase {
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

    func testRevocationPermitBindsNamedIssuerAndDistinctPurpose() throws {
        let issuer = "fixture-old-codex"
        var form = MachineApprovalWire.form()
        form["body"] = ["issuer_id": issuer]
        let input = try MachineApprovalWire.encode(form)
        let owner = "00000000-0000-4000-8000-000000000007"
        let entry = ["id": owner, "intent_sha256": input.sha256, "owner_issuer": owner, "authority_epoch": "1"]
        let plist = [MachineApprovalPermit.Use.revocation.rawValue: [entry]]
        let permit = try MachineApprovalPermit.find(in: plist, digest: input.sha256, issuer: owner, epoch: "1", use: .revocation)
        let intent = try MachineRevocationIntent(input, permit: permit, target: issuer)
        XCTAssertEqual(try intent.target.intent().route, ["v1", "auth", "issuers", issuer, "revoke"])
        let parts = try intent.target.intent().parts()
        XCTAssertEqual(parts.wire, Data("{}".utf8))
        XCTAssertEqual(parts.normalized, try MachineApprovalWire.encode(["issuer_id": issuer]))
        XCTAssertThrowsError(try MachineApprovalPermit.find(in: plist, digest: input.sha256, issuer: owner, epoch: "1"))
        XCTAssertThrowsError(try MachineRevocationIntent(input, permit: permit, target: "fixture-other"))
        form["body"] = ["issuer_id": owner]
        XCTAssertThrowsError(try MachineRevocationIntent(MachineApprovalWire.encode(form), permit: permit, target: issuer))
    }

    func testNamedRevocationUsesExactSignedArgumentsAndVerifiesReceipt() async throws {
        let fixture = try MachineApprovalFixture()
        defer { fixture.server.close() }
        let client = try await fixture.bind()
        let result = try await client.revokeMachine(fixture.revocation())
        XCTAssertEqual(result, fixture.command)
        XCTAssertEqual(fixture.validSubmissions.values, [true])
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/auth/issuers/fixture-old-codex/revoke" }.count, 1)
        await client.close()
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

    func testMacHandoffRetainsOnlyOriginalApprovalAfterLostAcknowledgment() async throws {
        let fixture = try MachineApprovalFixture()
        defer { fixture.server.close() }
        let client = try await fixture.bind()
        let approval = try await client.approveMachine(fixture.intent)
        let privateStore = MachineApprovalStorage(underlying: fixture.storage, permitID: "mac-uncertain")
        XCTAssertNil(try privateStore.reserve())
        XCTAssertThrowsError(try MachineApprovalCommand.completeMacApproval(approval, storage: privateStore) { id, _ in
            XCTAssertEqual(try privateStore.reserve(), .issued(id))
            throw MacPairingChannel.Failure.uncertain
        })
        XCTAssertEqual(try privateStore.reserve(), .issued(fixture.approvalID))
        let retained = try XCTUnwrap(privateStore.read("attempt"))
        XCTAssertFalse(String(decoding: retained, as: UTF8.self).contains(fixture.handoff))
        await client.close()
    }

    func testMaintenanceRetryUsesOriginalAdmissionWhenAcknowledgmentWasLost() async throws {
        try await assertMaintenanceRetry(committedBeforeLoss: false)
        try await assertMaintenanceRetry(committedBeforeLoss: true)
    }

    private func assertMaintenanceRetry(committedBeforeLoss: Bool) async throws {
        let route = try MaintenanceRetryFixture(committedBeforeLoss: committedBeforeLoss)
        let fixture = try MachineApprovalFixture(extra: route.respond)
        defer { fixture.server.close() }
        let pinned = try fixture.pinned(route.target)
        let client = try await fixture.bind()
        let journal = MachineApprovalStorage(underlying: fixture.storage, permitID: "fixture")
        XCTAssertNil(try journal.reserve())
        do {
            _ = try await MachineApprovalCommand.completeAdministration(pinned, prior: nil, client: client, storage: journal)
            XCTFail("A lost response reported success")
        } catch ClientError.outcomeUnknown(let id) { XCTAssertEqual(id, fixture.command) }
        let prior = try XCTUnwrap(journal.reserve())
        if !committedBeforeLoss { fixture.device.permit() }
        let result = try await MachineApprovalCommand.completeAdministration(pinned, prior: prior, client: client, storage: journal)
        XCTAssertEqual(result.command_id, fixture.command)
        let resolved = try journal.reserve()
        let repeated = try await MachineApprovalCommand.completeAdministration(pinned, prior: resolved, client: client, storage: journal)
        XCTAssertEqual(repeated.command_id, result.command_id)
        XCTAssertEqual(route.admissions.values.count, committedBeforeLoss ? 1 : 2)
        XCTAssertEqual(Set(route.admissions.values).count, 1)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/command-admissions" }.count, 1)
        XCTAssertEqual(try journal.reserve(), .resolved(fixture.command, "succeeded"))
        await client.close()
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
    static let revokeIssuer = "fixture-old-codex"
    let input: Data
    let intent: MachineApprovalIntent
    private let service: ScriptedService
    private let installation: OwnerInstallation
    private let extra: (@Sendable (LoopbackHTTPS.Request, LoopbackHTTPS.Reply, ScriptedService) -> Bool)?

    init(extra: (@Sendable (LoopbackHTTPS.Request, LoopbackHTTPS.Reply, ScriptedService) -> Bool)? = nil) throws {
        self.extra = extra
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint,
                                  issuer: UUID().uuidString.lowercased())
        installation = OwnerInstallation(origin: server.directOrigin, serverID: service.serverID,
                                         incarnation: service.incarnation, authorityEpoch: "1")
        input = try MachineApprovalWire.encode(MachineApprovalWire.form(installation: installation))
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

    func revocation() throws -> MachineRevocationIntent {
        var form = MachineApprovalWire.form(installation: installation)
        form["body"] = ["issuer_id": Self.revokeIssuer]
        let bytes = try MachineApprovalWire.encode(form)
        let entry = ["id": command, "intent_sha256": bytes.sha256, "owner_issuer": service.issuer, "authority_epoch": "1"]
        let permit = try MachineApprovalPermit.find(in: [MachineApprovalPermit.Use.revocation.rawValue: [entry]],
                                                    digest: bytes.sha256, issuer: service.issuer, epoch: "1", use: .revocation)
        return try .init(bytes, permit: permit, target: Self.revokeIssuer)
    }

    func pinned(_ target: MachineAdministration) throws -> PinnedMachineAdministration {
        var envelope = MachineApprovalWire.form(installation: installation)
        envelope["body"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(target.arguments))
        let bytes = try MachineApprovalWire.encode(envelope)
        let fields = ["id": command, "intent_sha256": bytes.sha256, "owner_issuer": service.issuer, "authority_epoch": "1"]
        let permits = [MachineApprovalPermit.Use.grants.rawValue: [fields]]
        let permit = try MachineApprovalPermit.find(in: permits, digest: bytes.sha256, issuer: service.issuer, epoch: "1", use: .grants)
        return try .init(bytes, permit: permit, target: target)
    }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        if extra?(request, reply, service) == true { return true }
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
        case ("POST", "/v1/auth/issuers/\(Self.revokeIssuer)/revoke"):
            let correct = service.verifiesCommand(request, normalizedArguments: ["issuer_id": Self.revokeIssuer])
            validSubmissions.add(correct && request.body == Data("{}".utf8))
            reply.json(["command_id": command, "command_outcome": "succeeded", "data": ["issuer_id": Self.revokeIssuer]],
                       headers: ["Cache-Control": "no-store"])
        case ("GET", "/v1/commands/\(command)"):
            reply.json(["command_id": command, "command_outcome": "succeeded",
                        "data": ["approval_id": approvalID]], headers: ["Cache-Control": "no-store"])
        default: return false
        }
        return true
    }
}

private final class MaintenanceRetryFixture: Sendable {
    let target: MachineAdministration
    let admissions = Record<String>()
    private let committedBeforeLoss: Bool
    private let writes = Record<String>()

    init(committedBeforeLoss: Bool) throws {
        self.committedBeforeLoss = committedBeforeLoss
        target = try .grants(issuer: "fixture-machine", capabilities: ["full"])
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        let receipt: [String: Any] = ["issuer_id": "fixture-machine", "capabilities": ["full"], "changed": true,
                                      "project_count": 1, "workspace_count": 2, "session_count": 2]
        if request.path == "/v1/auth/issuers/fixture-machine/grants" {
            guard let id = request.headers["checklist-command-id"], let admission = request.headers["checklist-command-admission"],
                  request.fields.count == 1, request.fields["capabilities"] as? [String] == ["full"],
                  service.verifiesCommand(request, normalizedArguments: ["issuer_id": "fixture-machine", "capabilities": ["full"]])
            else { reply.json(403, ["error": ["code": "OWNER_PROOF_REFUSED"]]); return true }
            admissions.add(admission)
            if writes.add(id) == 1 { reply.drop() }
            else { reply.json(["command_id": id, "command_outcome": "succeeded", "data": receipt]) }
        } else if let id = writes.values.first, request.path == "/v1/commands/\(id)" {
            if committedBeforeLoss || writes.values.count > 1 {
                reply.json(["command_id": id, "command_outcome": "succeeded", "data": receipt])
            } else { reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"]) }
        } else { return false }
        return true
    }
}
