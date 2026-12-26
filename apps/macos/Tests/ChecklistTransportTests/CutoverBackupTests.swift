@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    func testCutoverBackupSignsOnceAndVerifiesPublishedGeneration() async throws {
        let fixture = try CutoverBackupFixture()
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        let admitted = try await client.captureCutoverBackup(project: "moved")
        XCTAssertEqual(admitted.command_outcome, "accepted")
        XCTAssertEqual(admitted.command_id, fixture.command)
        XCTAssertEqual(admitted.operation_id, fixture.operation)
        XCTAssertNil(admitted.manifest_sha256)
        await client.close()

        let reopened = try await fixture.openPrepared(project: "moved")
        let verified = try await reopened.captureCutoverBackup(project: "moved")
        XCTAssertEqual(verified.command_outcome, "succeeded")
        XCTAssertEqual(verified.command_id, fixture.command)
        XCTAssertEqual(verified.backup_id, fixture.operation)
        XCTAssertEqual(verified.manifest_sha256, fixture.digest)
        XCTAssertEqual(verified.backup_keep_count, 2)
        XCTAssertEqual(fixture.submissions.values, [true])
        XCTAssertEqual(fixture.device.signaturesProduced, 3)
        await reopened.close()
    }

    func testCutoverBackupRecoversACommittedLostResponseWithoutSigningAgain() async throws {
        let fixture = try CutoverBackupFixture(initialReply: .lostAfterAcceptance)
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        let uncertain = try await client.captureCutoverBackup(project: "moved")
        XCTAssertEqual(uncertain.command_outcome, "unknown")
        XCTAssertEqual(uncertain.command_id, fixture.command)
        await client.close()

        let reopened = try await fixture.openPrepared(project: "moved")
        let lookup = try await reopened.captureCutoverBackup(project: "moved")
        XCTAssertEqual(lookup.command_outcome, "succeeded")
        XCTAssertEqual(lookup.command_id, fixture.command)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/command-admissions" }.count, 1)
        XCTAssertEqual(fixture.submissions.values, [true])
        await reopened.close()
    }

    func testCutoverBackupRetriesOnlyTheOriginalAdmissionAfterAuthoritativeAbsence() async throws {
        let fixture = try CutoverBackupFixture(initialReply: .lostBeforeAcceptance)
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        let uncertain = try await client.captureCutoverBackup(project: "moved")
        XCTAssertEqual(uncertain.command_outcome, "unknown")
        XCTAssertEqual(uncertain.command_id, fixture.command)
        await client.close()

        let reopened = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        let retried = try await reopened.captureCutoverBackup(project: "moved")
        XCTAssertEqual(retried.command_outcome, "accepted")
        XCTAssertEqual(retried.command_id, fixture.command)
        XCTAssertEqual(retried.operation_id, fixture.operation)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/command-admissions" }.count, 1)
        XCTAssertEqual(fixture.submissions.values, [true, true])
        let posts = fixture.server.requests.filter { $0.path == "/v1/commands/backup_create" }
        for name in ["checklist-command-admission", "checklist-command-id"] {
            XCTAssertEqual(posts.first?.headers[name], posts.last?.headers[name])
        }
        XCTAssertNotEqual(posts.first?.headers["checklist-challenge-id"], posts.last?.headers["checklist-challenge-id"])
        await reopened.close()
    }

    func testCutoverBackupDoesNotRetryOnAnUnqualifiedNotFoundResponse() async throws {
        let fixture = try CutoverBackupFixture(initialReply: .lostBeforeAcceptance, proxyNotFound: true)
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        _ = try await client.captureCutoverBackup(project: "moved")
        await assertError(.refused(status: 404, code: nil)) { try await client.captureCutoverBackup(project: "moved") }
        XCTAssertEqual(fixture.submissions.values, [true])
        await client.close()
    }

    func testCutoverBackupDoesNotRetryWhenTheSecondLookupFindsAnUnknownReceipt() async throws {
        let fixture = try CutoverBackupFixture(initialReply: .foundDuringRetry)
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        _ = try await client.captureCutoverBackup(project: "moved")
        let receipt = try await client.captureCutoverBackup(project: "moved")
        XCTAssertEqual(receipt.command_outcome, "unknown")
        XCTAssertEqual(receipt.operation_id, fixture.operation)
        XCTAssertEqual(fixture.submissions.values, [true])
        await client.close()
    }

    func testExplicitCutoverBackupRetryMakesANewCommandOnlyAfterTerminalRejection() async throws {
        let fixture = try CutoverBackupFixture(initialReply: .rejectedOnRecovery)
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        _ = try await client.captureCutoverBackup(project: "moved")
        let rejected = try await client.captureCutoverBackup(project: "moved")
        XCTAssertEqual(rejected.command_outcome, "rejected")
        XCTAssertEqual(rejected.command_id, fixture.command)
        XCTAssertEqual(fixture.submissions.values, [true])

        fixture.device.permit()
        let retried = try await client.captureCutoverBackup(project: "moved", rejectedOperation: fixture.operation)
        XCTAssertEqual(retried.command_outcome, "accepted")
        XCTAssertEqual(retried.command_id, fixture.retryCommand)
        XCTAssertEqual(retried.operation_id, fixture.retryOperation)
        XCTAssertEqual(fixture.submissions.values, [true, true])
        await client.close()
    }

    func testExplicitCutoverBackupRetryRefusesMissingOrSuccessfulIntent() async throws {
        let fixture = try CutoverBackupFixture()
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        await assertError(.stale) {
            try await client.captureCutoverBackup(project: "moved", rejectedOperation: fixture.operation)
        }
        XCTAssertTrue(fixture.submissions.values.isEmpty)
        fixture.device.permit()
        _ = try await client.captureCutoverBackup(project: "moved")
        await assertError(.stale) {
            try await client.captureCutoverBackup(project: "moved", rejectedOperation: fixture.operation)
        }
        XCTAssertEqual(fixture.submissions.values, [true])
        await client.close()
    }

    func testExplicitCutoverBackupRetryRefusesDifferentCanonicalIntentBeforeLookup() async throws {
        let fixture = try CutoverBackupFixture(initialReply: .rejectedOnRecovery)
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        _ = try await client.captureCutoverBackup(project: "moved")
        try await fixture.replaceStoredBackupArguments(client)
        let lookups = fixture.server.requests.filter { $0.path == "/v1/commands/\(fixture.command)" }
        await assertError(.stale) {
            try await client.captureCutoverBackup(project: "moved", rejectedOperation: fixture.operation)
        }
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/commands/\(fixture.command)" }.count,
                       lookups.count)
        XCTAssertEqual(fixture.submissions.values, [true])
        await client.close()
    }

    func testExplicitCutoverBackupRetryRefusesUntrustedRejectionOrWrongOperation() async throws {
        for response: CutoverBackupFixture.InitialReply in [.rejectedOnRecovery, .untrustedRejection] {
            let fixture = try CutoverBackupFixture(initialReply: response)
            defer { fixture.server.close() }
            let client = try await fixture.openPrepared(project: "moved")
            fixture.device.permit()
            _ = try await client.captureCutoverBackup(project: "moved")
            let operation = response == .rejectedOnRecovery ? fixture.retryOperation : fixture.operation
            await assertError(.stale) {
                try await client.captureCutoverBackup(project: "moved", rejectedOperation: operation)
            }
            XCTAssertEqual(fixture.submissions.values, [true])
            await client.close()
        }
    }

    func testExplicitCutoverBackupRetryRecoversLostNewReplyWithoutSigningAgain() async throws {
        let fixture = try CutoverBackupFixture(initialReply: .rejectedThenLostRetry)
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        fixture.device.permit()
        _ = try await client.captureCutoverBackup(project: "moved")
        fixture.device.permit()
        let lost = try await client.captureCutoverBackup(project: "moved", rejectedOperation: fixture.operation)
        XCTAssertEqual(lost.command_outcome, "unknown")
        XCTAssertEqual(lost.command_id, fixture.retryCommand)
        await client.close()

        let reopened = try await fixture.openPrepared(project: "moved")
        let recovered = try await reopened.captureCutoverBackup(project: "moved")
        XCTAssertEqual(recovered.command_outcome, "succeeded")
        XCTAssertEqual(recovered.backup_id, fixture.retryOperation)
        XCTAssertEqual(recovered.command_id, fixture.retryCommand)
        XCTAssertEqual(fixture.submissions.values, [true, true])
        await reopened.close()
    }

    func testCutoverBackupRefusesWrongProjectBeforeAdmission() async throws {
        let fixture = try CutoverBackupFixture()
        defer { fixture.server.close() }
        let client = try await fixture.openPrepared(project: "moved")
        await assertError(.refused(status: 404, code: "NOT_FOUND")) {
            try await client.captureCutoverBackup(project: "wrong")
        }
        XCTAssertFalse(fixture.server.requests.contains { $0.path == "/v1/command-admissions" })
        XCTAssertTrue(fixture.submissions.values.isEmpty)
        await client.close()
    }

    func testCutoverBackupRefusesUnexpectedRetentionAndGeneration() async throws {
        let retention = try CutoverBackupFixture(keepCount: 1)
        defer { retention.server.close() }
        let first = try await retention.openPrepared(project: "moved")
        await assertError(.invalidResponse) { try await first.captureCutoverBackup(project: "moved") }
        XCTAssertFalse(retention.server.requests.contains { $0.path == "/v1/command-admissions" })
        await first.close()

        let generation = try CutoverBackupFixture(mismatchedManifest: true)
        defer { generation.server.close() }
        let second = try await generation.openPrepared(project: "moved")
        generation.device.permit()
        _ = try await second.captureCutoverBackup(project: "moved")
        await assertError(.integrity) { try await second.captureCutoverBackup(project: "moved") }
        XCTAssertEqual(generation.submissions.values, [true])
        await second.close()
    }
}

private final class CutoverBackupFixture: Sendable {
    enum InitialReply: Sendable {
        case accepted, lostAfterAcceptance, lostBeforeAcceptance, foundDuringRetry
        case rejectedOnRecovery, rejectedThenLostRetry, untrustedRejection

        var rejectsFirstBackup: Bool {
            [.rejectedOnRecovery, .rejectedThenLostRetry, .untrustedRejection].contains(self)
        }
    }

    let server: LoopbackHTTPS
    let device = SoftwareDevice()
    let submissions = Record<Bool>()
    let command = "00000000-0000-4000-8000-000000000001"
    let operation = "00000000-0000-4000-8000-000000000002"
    let retryCommand = "00000000-0000-4000-8000-000000000003"
    let retryOperation = "00000000-0000-4000-8000-000000000004"
    let digest = Data("synthetic backup manifest".utf8).sha256
    private let service: ScriptedService
    private let installation: OwnerInstallation
    private let storage = MemoryVault()
    private let initialReply: InitialReply
    private let keepCount: Int
    private let mismatchedManifest: Bool
    private let proxyNotFound: Bool
    private let commandLookups = Record<Bool>()
    private let admissions = Record<Bool>()

    init(
        initialReply: InitialReply = .accepted, keepCount: Int = 2, mismatchedManifest: Bool = false,
        proxyNotFound: Bool = false
    ) throws {
        self.initialReply = initialReply
        self.keepCount = keepCount
        self.mismatchedManifest = mismatchedManifest
        self.proxyNotFound = proxyNotFound
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint,
                                  issuer: UUID().uuidString.lowercased())
        installation = OwnerInstallation(origin: server.directOrigin, serverID: service.serverID,
                                         incarnation: service.incarnation, authorityEpoch: "1")
        let key = try device.publicKey(in: installation)
        _ = try OwnerDeviceStore(files: storage).prepare(installation, issuer: service.issuer, replacing: false) {
            .init(publicKey: key, sealedReference: Data())
        }
        try service.registerImportedKey(key)
        service.install(on: server) { [weak self] request, reply in
            self?.respond(request, reply) ?? false
        }
    }

    func openPrepared(project: String) async throws -> ChecklistClient {
        let client = server.client(storage: storage, device: device)
        device.permit()
        try await client.finishImportedOwner(installation: installation, issuer: service.issuer, project: project)
        return client
    }

    func replaceStoredBackupArguments(_ client: ChecklistClient) async throws {
        let scope = try await client.currentScope()
        let fields = [scope.origin.description, scope.serverID, scope.incarnation, scope.authorityEpoch,
                      scope.issuer, scope.issuerGeneration]
        let account = "journal:" + Data(fields.joined(separator: "\n").utf8).sha256
        let body = try XCTUnwrap(storage.read(account))
        var journal = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: Any])
        var commands = try XCTUnwrap(journal["commands"] as? [[String: Any]])
        XCTAssertEqual(commands.count, 1)
        var intent = try XCTUnwrap(commands.first?["intent"] as? [String: Any])
        intent["arguments"] = Data(#"{"reason":"Different backup request"}"#.utf8).base64EncodedString()
        commands[0]["intent"] = intent
        journal["commands"] = commands
        try storage.write(JSONSerialization.data(withJSONObject: journal), to: account)
    }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects/moved/taxonomy"):
            reply.json(["data": ["revision": 1]])
        case ("POST", "/v1/command-admissions"):
            let number = admissions.add(true)
            let admitted = number == 2 && initialReply.rejectsFirstBackup ? retryCommand : command
            reply.json(["command_id": admitted, "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/backup_create"):
            submit(request, reply)
        case ("GET", "/v1/commands/\(command)"):
            lookup(reply)
        case ("GET", "/v1/commands/\(retryCommand)"):
            reply.json(["command_id": retryCommand, "command_outcome": "succeeded", "operation_id": retryOperation,
                        "data": generation(time: "2026-12-05T12:00:00.000031Z", backup: retryOperation)])
        case ("GET", "/v1/backups/\(operation)"):
            var receipt = generation(time: "2026-12-05T12:00:00.000031+00:00")
            if mismatchedManifest { receipt["manifest_sha256"] = String(repeating: "0", count: 64) }
            reply.json(["data": receipt])
        case ("GET", "/v1/backups/\(retryOperation)"):
            reply.json(["data": generation(time: "2026-12-05T12:00:00.000031+00:00", backup: retryOperation)])
        case ("GET", "/v1/queries/backup_retention_get"):
            reply.json(["data": ["backup_keep_count": keepCount]])
        default: return false
        }
        return true
    }

    private func submit(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        let signed = service.verifiesCommand(request)
        let valid = signed && request.fields.keys.sorted() == ["reason"] &&
            request.fields["reason"] as? String == "First verified backup after cutover"
        submissions.add(valid)
        if !valid { reply.json(403, ["error": ["code": "FORBIDDEN"]]); return }
        if [.lostAfterAcceptance, .lostBeforeAcceptance, .foundDuringRetry].contains(initialReply),
           submissions.values.count == 1 { reply.end(); return }
        let retrying = initialReply.rejectsFirstBackup && submissions.values.count == 2
        if retrying && initialReply == .rejectedThenLostRetry { reply.end(); return }
        reply.json(202, ["command_id": retrying ? retryCommand : command, "command_outcome": "accepted",
                         "operation_id": retrying ? retryOperation : operation])
    }

    private func lookup(_ reply: LoopbackHTTPS.Reply) {
        let lookupCount = commandLookups.add(true)
        if initialReply.rejectsFirstBackup {
            let body: [String: Any] = ["command_id": command, "command_outcome": "rejected", "operation_id": operation,
                                       "error": ["code": "OBJECT_EFFECT_UNPROVED"]]
            if initialReply == .untrustedRejection { reply.json(409, body) }
            else { reply.json(409, body, headers: ["Cache-Control": "no-store"]) }
            return
        }
        if initialReply == .foundDuringRetry && lookupCount > 1 {
            reply.json(409, ["command_id": command, "command_outcome": "unknown", "operation_id": operation])
            return
        }
        if [.lostBeforeAcceptance, .foundDuringRetry].contains(initialReply) && submissions.values.count == 1 {
            if proxyNotFound { reply.send(404); return }
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            return
        }
        reply.json(["command_id": command, "command_outcome": "succeeded", "operation_id": operation,
                    "data": generation(time: "2026-12-05T12:00:00.000031Z")])
    }

    private func generation(time: String, backup: String? = nil) -> [String: Any] {
        ["backup_id": backup ?? operation, "status": "complete", "format": "checklist-store-snapshot",
         "manifest_sha256": digest, "verified_at": time]
    }
}
