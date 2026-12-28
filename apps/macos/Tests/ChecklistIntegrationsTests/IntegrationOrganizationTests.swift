import Foundation
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistTestFixtures

final class IntegrationOrganizationTests: XCTestCase {
    func testAuthorizationDiscoveryOmitsProjectOrganizationAndRemotes() async throws {
        let reads = Record<IntegrationsReadRequest>()
        let api = client(reads, reply: """
            {"data":{"connection_id":"a","provider_id":"github","has_more":true,"next_cursor":"second",
            "organizations":[{"id":"me","display_name":"My repositories"}]}}
            """)
        var request = ScopesListRequest(connectionID: "a")
        request.organization = "wrong"
        request.gitRemotes = ["origin=https://example.test/a/repo"]
        let page = try await api.fetchOrganizations(request)
        XCTAssertEqual(page.organizations, [.init(id: "me", displayName: "My repositories")])
        XCTAssertEqual(page.nextCursor, "second")
        let read = try XCTUnwrap(reads.values.first)
        XCTAssertNil(read.projectID)
        XCTAssertEqual(read.path, ["v1", "queries", "integration_scopes_list"])
        XCTAssertEqual(parameters(read), ["connection_id": "a", "limit": "25", "organizations_only": "true"])
    }

    func testProjectOwnerDiscoveryAndFilteredAndLegacyScopeLists() async throws {
        let reads = Record<IntegrationsReadRequest>()
        let api = client(reads, reply: """
            {"connection_id":"a","provider_id":"gitea","has_more":false,"organizations":[]}
            """)
        var request = ScopesListRequest(connectionID: "a", projectID: "p", query: "fleet", cursor: "cursor", limit: 12)
        _ = try await api.fetchOrganizations(request)
        let read = try XCTUnwrap(reads.values.first)
        XCTAssertEqual(read.projectID, "p")
        XCTAssertEqual(parameters(read), ["project_id": "p", "connection_id": "a", "limit": "12",
                                          "organizations_only": "true", "query": "fleet", "cursor": "cursor"])
        let scopes = client(reads, reply: """
            {"connection_id":"a","provider_id":"gitea","has_more":false,"scopes":[
            {"canonical_id":"me/fleet","display_name":"Fleet","visibility":"private","host":"git.example"}]}
            """)
        let legacy = try await scopes.fetchScopes(request)
        XCTAssertNil(parameters(reads.values[1])["organization"])
        request.organization = "me"
        let filtered = try await scopes.fetchScopes(request)
        XCTAssertEqual(filtered, legacy)
        XCTAssertEqual(filtered.scopes.first?.canonicalID, "me/fleet")
        XCTAssertEqual(parameters(reads.values[2])["organization"], "me")
        XCTAssertNil(parameters(reads.values[2])["organizations_only"])
    }

    func testWrongAccountOrOldScopeListCannotActAsOrganizationDiscovery() async {
        for reply in [
            #"{"connection_id":"b","provider_id":"gitea","organizations":[],"has_more":false}"#,
            #"{"connection_id":"a","provider_id":"gitea","scopes":[],"has_more":false}"#
        ] {
            let api = client(Record(), reply: reply)
            do {
                _ = try await api.fetchOrganizations(.init(connectionID: "a"))
                XCTFail("Expected protocol error")
            } catch { XCTAssertEqual(error as? IntegrationsClientError, .invalidResponse) }
        }
    }

    private func parameters(_ read: IntegrationsReadRequest) -> [String: String] {
        Dictionary(uniqueKeysWithValues: read.queryItems.map { ($0.name, $0.value ?? "") })
    }

    private func client(_ reads: Record<IntegrationsReadRequest>, reply: String) -> IntegrationsHTTPClient {
        .init(bridge: .init(
            read: { request in reads.add(request); return Data(reply.utf8) },
            stageCredential: { _ in XCTFail("Unexpected credential staging"); throw IntegrationsClientError.invalidResponse },
            command: { _ in XCTFail("Unexpected write"); throw IntegrationsClientError.invalidResponse }
        ))
    }
}
