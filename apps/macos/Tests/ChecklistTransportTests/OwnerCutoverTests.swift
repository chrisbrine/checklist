@testable import ChecklistTestFixtures
import CryptoKit
import Security
import XCTest
@testable import ChecklistTransport

final class OwnerCutoverTests: XCTestCase {
    func testEnclaveKeyPolicyDisallowsInteraction() {
        XCTAssertEqual(EnclaveDevice.protection, kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
        XCTAssertEqual(EnclaveDevice.flags, [.privateKeyUsage])
        XCTAssertTrue(EnclaveDevice.noninteractive().interactionNotAllowed)
    }

    func testImportedOwnerUsesPreparedKeyThenRelaunchRefreshes() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let issuer = UUID().uuidString.lowercased()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint, issuer: issuer)
        let installation = OwnerInstallation(origin: server.directOrigin, serverID: service.serverID,
                                             incarnation: service.incarnation, authorityEpoch: "1")
        let storage = MemoryVault()
        let store = OwnerDeviceStore(files: storage)
        let prepared = OwnerDeviceRecord.Key(publicKey: try device.publicKey(in: installation), sealedReference: Data())
        _ = try store.prepare(installation, issuer: issuer, replacing: false) { prepared }
        XCTAssertThrowsError(try store.prepare(installation, issuer: issuer, replacing: false) { prepared })
        XCTAssertEqual(try EnclaveDevice(storage: store).publicKey(in: installation), prepared.publicKey)
        try service.registerImportedKey(prepared.publicKey)
        service.install(on: server)
        let client = server.client(storage: storage, device: device)
        device.permit()
        try await client.finishImportedOwner(installation: installation, issuer: issuer)
        await client.close()

        let record = try XCTUnwrap(store.read(installation))
        XCTAssertEqual(record.key, prepared)
        XCTAssertNil(record.preparedIssuer)
        XCTAssertEqual(record.binding?.scope.issuer, issuer)
        XCTAssertTrue(record.binding?.refresh?.isOwnerToken("refresh") == true)
        XCTAssertThrowsError(try store.prepare(installation, issuer: issuer, replacing: true) { prepared })

        let reopened = server.client(storage: storage, device: device)
        let probe = try await reopened.probe()
        XCTAssertTrue(probe.bound)
        device.permit()
        try await reopened.restoreOwnerAccess()
        XCTAssertEqual(service.refreshCount, 1)
        XCTAssertEqual(device.signaturesProduced, 2)
        XCTAssertEqual(server.requests.filter { $0.path == "/v1/auth/owner/reauth/finish" }.count, 1)
        XCTAssertFalse(server.requests.contains { $0.path.hasPrefix("/v1/auth/owner/pair/") })
        await reopened.close()
    }

    func testPromotionApprovalMatchesImporterWireVector() throws {
        let fixture = try PromotionVector()
        let approval = try fixture.approve()
        let encoded = try JSONEncoder().encode(approval)
        let envelope = try XCTUnwrap(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        XCTAssertEqual(Set(envelope.keys), ["statement", "signature"])
        let statement = try XCTUnwrap(envelope["statement"] as? [String: Any])
        XCTAssertEqual(statement["owner_device"] as? String, fixture.device)
        XCTAssertEqual(statement["owner_generation"] as? Int, 1)
        XCTAssertEqual(statement["expires_at"] as? String, "2000-01-01T00:00:00Z")
        XCTAssertEqual(statement["verification_digest"] as? [UInt8], Array(SHA256.hash(data: fixture.receipt)))
        let expected = try PromotionVector.message("owner-cutover-approval", statement)
        XCTAssertEqual(approval.signature.count, 64)
        XCTAssertTrue(fixture.owner.publicKey.isValidSignature(try .init(rawRepresentation: approval.signature), for: expected))
    }

    func testWatchReconnectsAfterRefusalAndLostRefreshFinish() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let eventRequests = Record<Bool>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events", eventRequests.add(true) == 1 else { return false }
            reply.json(401, ["error": ["code": "UNAUTHORIZED"]])
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        _ = try await client.probe()
        device.permit(3)
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        service.loseNextRefresh()
        let stream = Task { try await client.watchWithReconnect(apply: { _, _, _ in }, status: { _ in }) }
        let deadline = ContinuousClock.now + .seconds(3)
        while eventRequests.values.count < 2 && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        stream.cancel()
        _ = await stream.result
        XCTAssertEqual(eventRequests.values.count, 2)
        XCTAssertEqual(service.refreshCount, 1)
        XCTAssertEqual(server.requests.filter { $0.path == "/v1/auth/owner/reauth/finish" }.count, 1)
        await client.close()
    }

    func testPromotionRefusesWrongPurposeScopeAndVerifier() throws {
        let fixture = try PromotionVector()
        XCTAssertThrowsError(try fixture.approve(purpose: "independent-verification"))
        XCTAssertThrowsError(try fixture.approve(destination: UUID().uuidString.lowercased()))
        XCTAssertThrowsError(try fixture.approve(verifier: P256.Signing.PrivateKey().publicKey))
    }
}

private struct PromotionVector {
    let device = "00000000-0000-4000-8000-000000000001"
    let scope = PromotionScope(
        source: .init(store_id: "00000000-0000-4000-8000-000000000002", incarnation: "00000000-0000-4000-8000-000000000003"),
        target: .init(database_name: "test", server_id: "00000000-0000-4000-8000-000000000004",
                      incarnation: "00000000-0000-4000-8000-000000000005", object_bucket: "test",
                      server_origin: "https://localhost")
    )
    let owner: P256.Signing.PrivateKey
    let verifier: P256.Signing.PrivateKey
    let receipt: Data

    init() throws {
        // Fixed software keys for this public compatibility vector.
        owner = try .init(rawRepresentation: Data(repeating: 1, count: 32))
        verifier = try .init(rawRepresentation: Data(repeating: 2, count: 32))
        let digest = [UInt8](repeating: 4, count: 32)
        let statement: [String: Any] = [
            "destination": ["server": scope.target.server_id, "incarnation": scope.target.incarnation, "build": digest],
            "source_incarnation": scope.source.incarnation, "source_fence": scope.source.store_id,
            "source_snapshot": digest, "source_fence_digest": digest, "manifest_digest": digest,
            "projected_digest": digest, "target_graph_digest": digest, "discrepancies": 0,
        ]
        let signature = try verifier.signature(for: Self.message("independent-verification", statement))
        receipt = try Self.wire(["statement": statement, "signature": Array(signature.rawRepresentation)])
    }

    func approve(
        purpose: String = "owner-cutover-approval", destination: String? = nil, verifier: P256.Signing.PublicKey? = nil
    ) throws -> PromotionApproval {
        let target = PromotionScope.Target(
            database_name: scope.target.database_name, server_id: destination ?? scope.target.server_id,
            incarnation: scope.target.incarnation, object_bucket: scope.target.object_bucket, server_origin: scope.target.server_origin
        )
        let input = try Self.wire(["purpose": purpose, "verification": JSONSerialization.jsonObject(with: receipt)])
        return try PromotionApproval.sign(input, scope: .init(source: scope.source, target: target), device: device,
                                          verifier: verifier ?? self.verifier.publicKey) {
            try owner.signature(for: $0).rawRepresentation
        }
    }

    static func message(_ purpose: String, _ statement: [String: Any]) throws -> Data {
        try wire(["checklist-private-move-v1", purpose, statement])
    }

    private static func wire(_ value: Any) throws -> Data {
        // This vector has ASCII keys, fixed integers, UUIDs and a fixed timestamp.
        try JSONSerialization.data(withJSONObject: value, options: [.sortedKeys, .withoutEscapingSlashes])
    }
}
