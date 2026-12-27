@testable import ChecklistIntegrations
@testable import ChecklistPreferences
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import XCTest

/// End-to-end tests for `IntegrationsClientAdapter` over real loopback HTTPS (`OwnerFixture`).
@MainActor
final class IntegrationsClientAdapterTests: XCTestCase {
    func testValidationFailure422ParsesMissingPermissionsAndClearsJournal() async throws {
        let refusal = try await captureConnectRefusal(statusCode: 422, errorBody: [
            "code": "INTEGRATION_CREDENTIAL_VALIDATION_FAILED",
            "message": "Missing required permissions",
            "details": ["reason_code": "permission_missing", "missing_permissions": ["Issues: Read and write"]],
        ])
        XCTAssertEqual(refusal.status, 422)
        XCTAssertEqual(refusal.code, "INTEGRATION_CREDENTIAL_VALIDATION_FAILED")
        XCTAssertEqual(refusal.details.reasonCode, .permissionMissing)
        XCTAssertEqual(refusal.details.missingPermissions, ["Issues: Read and write"])
    }

    func testEdgeUnavailable503ParsesStatusAndRetryAfter() async throws {
        let refusal = try await captureConnectRefusal(statusCode: 503, errorBody: [
            "code": "INTEGRATION_EDGE_UNAVAILABLE",
            "message": "Edge temporarily unreachable",
            "details": ["retry_after_seconds": 60],
        ])
        XCTAssertEqual(refusal.status, 503)
        XCTAssertEqual(refusal.code, "INTEGRATION_EDGE_UNAVAILABLE")
        XCTAssertNotNil(refusal.details.retryAfterAt)
    }

    func testValidationRefusal400ParsesStatusAndCode() async throws {
        let refusal = try await captureConnectRefusal(statusCode: 400, errorBody: [
            "code": "INTEGRATION_CREDENTIAL_HANDLE_INVALID",
            "message": "Handle expired",
            "details": [:],
        ])
        XCTAssertEqual(refusal.status, 400)
        XCTAssertEqual(refusal.code, "INTEGRATION_CREDENTIAL_HANDLE_INVALID")
    }

    func testAuthoritative404OnRecoveryReturnsAbsentClearsJournalAndAllowsRetry() async throws {
        let seenIDs = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/commands/integration_connect" {
                guard service.verifiesCommand(request), let id = request.headers["checklist-command-id"] else { return false }
                if seenIDs.add(id) == 1 {
                    reply.send(200) // Truncated reply -> outcomeUnknown
                } else {
                    reply.json(200, [
                        "command_id": id, "command_outcome": "succeeded",
                        "data": [
                            "connection": [
                                "id": "conn-ok", "revision": 1, "provider_id": "github",
                                "host": "github.com", "account_display": "acme-bot",
                                "setup_method": "token", "state": "active",
                            ],
                        ],
                    ], headers: ["Cache-Control": "no-store"])
                }
                return true
            }
            if let firstID = seenIDs.values.first, request.path == "/v1/commands/" + firstID {
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
                return true
            }
            return false
        }
        try await fixture.withSession { _ in
            let api = IntegrationsClientAdapter.makeClient(client: fixture.client, namespace: UUID())
            fixture.device.permit(2)
            var unknownID: String?
            do {
                _ = try await api.connect(ConnectAccountRequest(providerID: "github", setupMethod: .token, credentialHandle: "h-lost"))
                XCTFail("Expected outcomeUnknown")
            } catch IntegrationsClientError.outcomeUnknown(let id) { unknownID = id }
            let cmdID = try XCTUnwrap(unknownID)
            let pendingBefore = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pendingBefore, [cmdID])

            let outcome = try await api.recoverCommandReceipt(commandID: cmdID)
            XCTAssertEqual(outcome, .absent)

            let pendingAfter = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pendingAfter.isEmpty)

            let retry = try await api.connect(ConnectAccountRequest(providerID: "github", setupMethod: .token, credentialHandle: "h-retry"))
            XCTAssertEqual(retry.connection.id, "conn-ok")
        }
    }

    private func captureConnectRefusal(
        statusCode: Int, errorBody: [String: Any]
    ) async throws -> (status: Int, code: String?, details: IntegrationsErrorDetails) {
        let payloadData = try JSONSerialization.data(withJSONObject: errorBody)
        let fixture = try OwnerFixture { request, reply, service in
            guard request.path == "/v1/commands/integration_connect",
                  service.verifiesCommand(request),
                  let id = request.headers["checklist-command-id"],
                  let errorObj = try? JSONSerialization.jsonObject(with: payloadData) else { return false }
            reply.json(statusCode, [
                "command_id": id, "command_outcome": "rejected", "error": errorObj,
            ], headers: ["Cache-Control": "no-store"])
            return true
        }
        var captured: (Int, String?, IntegrationsErrorDetails)?
        try await fixture.withSession { _ in
            let api = IntegrationsClientAdapter.makeClient(client: fixture.client, namespace: UUID())
            fixture.device.permit()
            do {
                _ = try await api.connect(ConnectAccountRequest(providerID: "github", setupMethod: .token, credentialHandle: "h-ref"))
                XCTFail("Expected refusal \(statusCode)")
            } catch let IntegrationsClientError.refused(status, code, _, details) {
                captured = (status, code, details)
            }
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pending.isEmpty)
        }
        return try XCTUnwrap(captured)
    }
}
