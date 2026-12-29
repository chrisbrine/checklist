import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistNativeHandoff
@testable import ChecklistOwner
@testable import ChecklistTransport

final class ConversationRouteTests: XCTestCase, @unchecked Sendable {
    private static let ticket = WatchID("project", "ticket")
    private static let readiness = "/v1/queries/delivery_host_status"
    private static let revoke = "/v1/commands/connection_revoke"
    private static let allow = "/v1/commands/connection_allow"
    private static let sessions = "/v1/projects/project/sessions"

    func testExactProviderReadAndQuietLegacyRefusalWithoutRetry() async throws {
        let reads = Record<Bool>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == Self.readiness else { return false }
            let fields = URLComponents(string: "https://localhost?" + (request.query ?? ""))?.queryItems ?? []
            let exact = fields.count == 6 && Set(fields) == Set(Self.readAddress.map { URLQueryItem(name: $0, value: $1) })
            Self.respondRead(reads.add(exact), reply: reply)
            return true
        }
        try await fixture.withSession { _ in
            let access = try Self.access()
            let observed = try await ConversationReadiness.read(access.address, provider: "codex", using: fixture.client)
            XCTAssertEqual(observed?.missing, .observation)
            XCTAssertEqual(observed?.observation?.message, "note")
            XCTAssertEqual(observed?.observation?.delivery, "delivery")
            let unconfigured = try await ConversationReadiness.read(access.address, provider: "codex", using: fixture.client)
            XCTAssertEqual(unconfigured?.missing, .binding)
            XCTAssertNil(unconfigured?.observation)
            for _ in 0..<2 {
                let unavailable = try await ConversationReadiness.read(access.address, provider: "codex", using: fixture.client)
                XCTAssertNil(unavailable)
            }
            await self.expectReadFailure(access.address, fixture: fixture, .invalidResponse)
            await self.expectReadFailure(access.address, fixture: fixture, .refused(status: 403, code: "FORBIDDEN"))
        }
        XCTAssertEqual(reads.values, Array(repeating: true, count: 6))
    }

    func testSignedRevokeAndAllowUseDecimalGenerationAndOriginalReceiptAfterRotation() async throws {
        let writes = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == Self.sessions {
                OwnerFixture.respond(reply, data: ["sessions": [Self.session(revoked: !writes.values.isEmpty)]])
            } else if request.path == Self.revoke || request.path == Self.allow {
                let revoked = request.path == Self.revoke
                let generation = request.fields["authorization_generation"] as? String
                writes.add(generation ?? "")
                let allowed = Self.exactWrite(request, revoked: revoked)
                OwnerFixture.accept(request, using: service, reply, data: Self.receipt(revoked: revoked), allowed: allowed)
            } else { return false }
            return true
        }
        try await fixture.withSession { scope in
            let revoke = try Self.access()
            let receipt = try await self.send(revoke, fixture, scope)
            let allow = try Self.access(revoked: true)
            XCTAssertEqual(try allow.receipt(receipt, original: revoke.commandFeature.content),
                           "Conversation disconnected. Retained claims need recovery.")
            XCTAssertThrowsError(try allow.receipt(receipt))
            let allowed = try await self.send(allow, fixture, scope)
            XCTAssertEqual(try allow.receipt(allowed), "The conversation can reconnect.")
        }
        XCTAssertEqual(writes.values, ["3", "4"])
    }

    func testPreviouslyInstalledDigestRecoversExactReceiptAfterRotation() throws {
        let framed = "17:connection_revoke1:712:installation1:3"
        let legacy = Data(Data(framed.utf8).ownerDigest.utf8)
        let access = try Self.access(revoked: true)
        let receipt = Self.receipt(revoked: true)
        XCTAssertEqual(try access.receipt(wire(receipt), original: legacy),
                       "Conversation disconnected. Retained claims need recovery.")
        for wrong in [["authorization_generation": "5"], ["project_id": "other"], ["session_id": "other"]] {
            let changed = receipt.merging(wrong) { _, value in value }
            XCTAssertThrowsError(try access.receipt(wire(changed), original: legacy))
        }
        let otherInstallation = Data("connection_revoke\n7\n3\nother-installation".utf8)
        XCTAssertThrowsError(try access.receipt(wire(receipt), original: otherInstallation))
    }

    func testStaleSessionStopsBeforeWritingAndOptionalRouteDoesNotRetry() async throws {
        let reads = Record<Bool>()
        let writes = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == Self.sessions {
                let stale = reads.add(true) == 1
                let row = Self.session(revoked: false).merging(["revision": stale ? 6 : 7]) { _, value in value }
                OwnerFixture.respond(reply, data: ["sessions": [row]])
            } else if request.path == Self.revoke {
                XCTAssertTrue(service.verifiesCommand(request, projectIDInBody: true))
                writes.add(request.path)
                reply.json(501, ["error": ["code": "NOT_IMPLEMENTED"]], headers: ["Cache-Control": "no-store"])
            } else if request.path.hasPrefix("/v1/commands/"), request.method == "GET" {
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            } else { return false }
            return true
        }
        try await fixture.withSession { scope in
            let access = try Self.access()
            do {
                _ = try await self.send(access, fixture, scope)
                XCTFail("A replaced revision was signed")
            } catch WatchIssue.changed {}
            XCTAssertTrue(writes.values.isEmpty)
            do {
                _ = try await self.send(access, fixture, scope)
                XCTFail("The absent route reported success")
            } catch let error as ClientError {
                XCTAssertTrue(error.isUnavailableProjection)
            }
            let original = try await fixture.client.featureCommand(for: access.feature)
            XCTAssertNil(original)
        }
        XCTAssertEqual(writes.values, [Self.revoke])
        XCTAssertEqual(reads.values.count, 3)
    }

    private func expectReadFailure(_ address: ConversationAddress, fixture: OwnerFixture, _ expected: ClientError) async {
        do {
            _ = try await ConversationReadiness.read(address, provider: "codex", using: fixture.client)
            XCTFail("Read returned an unqualified observation")
        } catch { XCTAssertEqual(error as? ClientError, expected) }
    }

    private func send(_ access: ConversationAccess, _ fixture: OwnerFixture, _ scope: InstallationScope) async throws -> WatchValue {
        fixture.device.permit()
        let result = try await access.action(using: fixture.client, selected: { true })
            .send(using: fixture.client, scope: scope, feature: access.commandFeature)
        guard case .committed(let id, let data) = result else { throw ClientError.invalidResponse }
        try await fixture.client.retireFeature(access.feature, commandID: id)
        return data
    }

    private static let readAddress = ["project_id": "project", "task_id": "ticket", "session_id": "session",
                                      "installation": "installation", "authorization_generation": "3", "expected_revision": "7"]

    private static func respondRead(_ index: Int, reply: LoopbackHTTPS.Reply) {
        switch index {
        case 3: reply.json(404, ["error": ["code": "NOT_FOUND"]])
        case 4: reply.json(501, ["error": ["code": "NOT_IMPLEMENTED"]])
        case 6: reply.json(403, ["error": ["code": "FORBIDDEN"]])
        default:
            let address = readAddress.filter { $0.key != "expected_revision" } as [String: Any]
            let observation = ["message_id": "note", "delivery_id": "delivery", "status": "uncertain",
                               "observed_at": "2026-12-07T16:42:00.123Z"]
            OwnerFixture.respond(reply, data: address.merging([
                "provider": "codex", "readiness": index == 2 ? "unavailable" : "unknown",
                "missing_capability": index == 2 ? "desktop_host_binding" : "current_host_readiness",
                "revision": index == 5 ? 8 : 7, "last_host_observation": index == 2 ? (NSNull() as Any) : observation,
            ]) { _, value in value })
        }
    }

    private static func access(revoked: Bool = false) throws -> ConversationAccess {
        try XCTUnwrap(ConversationAccess(ticket: ticket, record: wire(session(revoked: revoked))))
    }

    private static func session(revoked: Bool) -> [String: Any] {
        ["id": "session", "project_id": "project", "provider": "codex", "role": "worker",
         "installation": "installation", "state": revoked ? "revoked" : "connected", "owner_revoked": revoked,
         "authorization_generation": revoked ? "4" : "3", "revision": revoked ? 8 : 7]
    }

    private static func exactWrite(_ request: LoopbackHTTPS.Request, revoked: Bool) -> Bool {
        let target = readAddress.filter { $0.key != "expected_revision" && $0.key != "authorization_generation" }
        return request.fields.count == 6 && target.allSatisfy { request.fields[$0.key] as? String == $0.value } &&
            request.fields["authorization_generation"] as? String == (revoked ? "3" : "4") &&
            request.fields["expected_revision"] as? Int == (revoked ? 7 : 8)
    }

    private static func receipt(revoked: Bool) -> [String: Any] {
        var receipt: [String: Any] = ["project_id": "project", "session_id": "session",
                                      "authorization_generation": "4", "revision": revoked ? 8 : 9]
        if revoked {
            receipt["state"] = "revoked"
            receipt["disconnected"] = true
            receipt["released_attempt_ids"] = ["released"]
            receipt["pending_attempt_ids"] = ["pending"]
        } else {
            receipt["state"] = "reconnect_pending"
            receipt["allowed"] = true
        }
        return receipt
    }
}
