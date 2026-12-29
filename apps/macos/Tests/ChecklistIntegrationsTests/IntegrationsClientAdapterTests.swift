@testable import ChecklistIntegrations
@testable import ChecklistIntegrationsSettings
@testable import ChecklistPreferences
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Darwin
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

    func testRealProjectsRowResolvesVerifiedBindingRemotesOverLoopbackHTTPS() async throws {
        let searchRoot = FileManager.default.temporaryDirectory.appendingPathComponent("cl756-e2e-\(UUID().uuidString)")
        let decoyDir = searchRoot.appendingPathComponent("decoy-label"), realDir = searchRoot.appendingPathComponent("checkout-xyz")
        try FileManager.default.createDirectory(at: decoyDir.appendingPathComponent(".git"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: realDir.appendingPathComponent(".git"), withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: searchRoot) }
        try "[remote \"origin\"]\n\turl = https://github.com/decoy/decoy-label.git\n".write(to: decoyDir.appendingPathComponent(".git/config"), atomically: true, encoding: .utf8)
        try "[remote \"origin\"]\n\turl = git@github.com:unrelated-org/completely-different-repo.git?x=1#section\n".write(to: realDir.appendingPathComponent(".git/config"), atomically: true, encoding: .utf8)
        var st = stat(); XCTAssertEqual(stat(realDir.path, &st), 0)
        let rootRef = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        let rootFingerprint = IntegrationGitConfig.workspaceFingerprint(rootRef: rootRef, device: UInt64(bitPattern: Int64(st.st_dev)), inode: UInt64(st.st_ino))
        let capturedQuery = Record<String>()
        let fixture = try makeVerifiedBindingFixture(rootRef: rootRef, rootFingerprint: rootFingerprint, capturedQuery: capturedQuery)
        try await fixture.withSession { _ in
            let namespace = UUID()
            let row: [String: Any] = ["id": "p-alpha", "name": "Moonlight", "key_prefix": "ML", "workspace_label": "decoy-label", "archived": false]
            let mapped = IntegrationsSettingsTab.mapProjects([StorageProject(id: row["id"] as! String, name: row["name"] as! String, archived: row["archived"] as! Bool)])
            let api = IntegrationsClientAdapter.makeClient(client: fixture.client, namespace: namespace)
            var config = LinkProjectConfig(
                providers: [IntegrationTestFixtures.githubManifest()],
                connections: [IntegrationConnection(id: "c-1", providerID: "github", accountDisplay: "bot", state: .active)],
                projects: mapped, preselectedProjectID: "p-alpha", preselectedConnectionID: "c-1"
            )
            config.loadProjectGitRemotes = { pid in
                await IntegrationsWorkspaceRemotesLoader.loadRemotes(client: fixture.client, projectID: pid, namespace: namespace, searchRoots: [searchRoot])
            }
            let vm = LinkProjectViewModel(client: api, config: config)
            await vm.loadOrganizations()
            XCTAssertNil(vm.selectedOrganizationID)
            vm.selectOrganization("unrelated-org")
            await vm.loadScopes()
            let decoded = try XCTUnwrap(capturedQuery.values.first).removingPercentEncoding ?? ""
            XCTAssertTrue(decoded.contains("project_id=p-alpha"))
            XCTAssertTrue(decoded.contains("organization=unrelated-org"))
            XCTAssertTrue(decoded.contains("git_remotes=origin=https://github.com/unrelated-org/completely-different-repo.git"))
            XCTAssertFalse(decoded.contains("?x=1") || decoded.contains("#section") || decoded.contains("decoy"))
            XCTAssertEqual(vm.visibleSuggestions.map(\.scopeCanonicalID), ["unrelated-org/completely-different-repo"])
        }
    }

    private func makeVerifiedBindingFixture(
        rootRef: String, rootFingerprint: String, capturedQuery: Record<String>
    ) throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            if request.path == "/v1/projects/p-alpha/settings" {
                reply.json(200, [
                    "data": [
                        "id": "p-alpha",
                        "workspace_binding": [
                            "revision": 2, "label": "decoy-label", "machine_id": "m-1",
                            "root_ref": rootRef, "root_fingerprint": rootFingerprint,
                            "machine_generation": 1, "machine_grant_generation": 1,
                        ],
                    ],
                ])
                return true
            }
            if request.path == "/v1/queries/integration_scopes_list" {
                let rawQuery = request.query ?? ""
                if rawQuery.contains("organizations_only=true") {
                    reply.json(200, ["data": ["connection_id": "c-1", "provider_id": "github", "has_more": false,
                                              "organizations": [["id": "unrelated-org", "display_name": "Unrelated"]]]])
                    return true
                }
                capturedQuery.add(rawQuery)
                let decodedQuery = rawQuery.removingPercentEncoding ?? rawQuery
                let hasExpectedRemote = decodedQuery.contains("git_remotes=origin=https://github.com/unrelated-org/completely-different-repo.git")
                let sugs: [[String: Any]] = hasExpectedRemote
                    ? [["canonical_id": "unrelated-org/completely-different-repo", "display_name": "unrelated-org/completely-different-repo", "visibility": "private", "reason": "git_remote_exact", "remote_name": "origin"]]
                    : []
                reply.json(200, [
                    "data": [
                        "connection_id": "c-1", "provider_id": "github",
                        "scopes": [["canonical_id": "unrelated-org/completely-different-repo", "display_name": "unrelated-org/completely-different-repo", "visibility": "private", "host": "github.com"]],
                        "suggestions": sugs, "has_more": false,
                    ],
                ])
                return true
            }
            return false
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
