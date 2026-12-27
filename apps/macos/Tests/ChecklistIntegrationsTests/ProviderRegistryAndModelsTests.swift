import Foundation
import XCTest
@testable import ChecklistIntegrations

final class ProviderRegistryAndModelsTests: XCTestCase {
    func testDecodesRealServerOverviewAndScopesPayloads() throws {
        // Real `checklist-api-integrations` JSON shapes (`ConnectionSummary`, `LinkSummary`, `ScopesListResponse`).
        let overviewJSON = """
        {
          "connections": [{
            "id": "conn-1", "provider_id": "github", "host": "api.github.com",
            "account_display": "acme-bot", "setup_method": "token", "credential_kind": "fine_grained_pat",
            "has_credential": true, "granted_scopes": ["issues:write"], "missing_permissions": [],
            "permission_summary": "Issues: read and write", "state": "active", "revision": 3,
            "created_at": "2026-12-26T16:10:00Z", "updated_at": "2026-12-26T16:10:00Z"
          }],
          "links": [{
            "id": "link-1", "connection_id": "conn-1", "provider_id": "github", "host": "api.github.com",
            "external_scope": "acme/sudoku", "scope_display": "acme/sudoku", "visibility": "public",
            "project_id": "p-1", "epic_mode": "existing", "epic_id": "e-1", "filters": {},
            "start_mode": "all_open", "start_mode_locked": true,
            "write_back_config": { "close_on_done": false, "comment_on_cancel": true, "comment_style": "fixed_only" },
            "activity_notes_enabled": false, "per_run_cap": 25, "has_webhook_secret": false,
            "state": "active", "health_state": "healthy",
            "last_run_summary": { "new": 4, "skipped": 9, "carried_over": 2, "failed": 0 },
            "revision": 5, "created_at": "2026-12-26T16:10:00Z", "updated_at": "2026-12-26T16:10:00Z"
          }]
        }
        """
        let overview = try IntegrationsJSONCodec.makeDecoder().decode(IntegrationsOverviewPayload.self, from: Data(overviewJSON.utf8))
        let link = try XCTUnwrap(overview.links.first)
        XCTAssertFalse(link.writeBack.closeOnDone)
        XCTAssertEqual(link.writeBack.commentStyle, .fixedOnly)
        XCTAssertEqual(link.lastResult?.newCount, 4)
        XCTAssertEqual(link.lastResult?.carriedOverCount, 2)
        XCTAssertEqual(link.lastResult?.skippedCount, 9)

        // Real server `ScopesListResponse` where `ScopeSuggestion` omits `connection_id` and `project_id`.
        let scopesJSON = """
        {
          "connection_id": "conn-1", "provider_id": "github", "has_more": false,
          "scopes": [{ "canonical_id": "acme/sudoku", "display_name": "acme/sudoku", "visibility": "public", "host": "api.github.com" }],
          "suggestions": [{ "canonical_id": "acme/sudoku", "display_name": "acme/sudoku", "reason": "matches origin remote", "remote_name": "origin" }]
        }
        """
        let page = try IntegrationsJSONCodec.makeDecoder().decode(IntegrationScopesPage.self, from: Data(scopesJSON.utf8))
        XCTAssertEqual(page.suggestions.count, 1)
        XCTAssertEqual(page.suggestions.first?.scopeCanonicalID, "acme/sudoku")
        XCTAssertNil(page.suggestions.first?.projectID)
    }

    func testDecodesSyntheticFourthProviderAndUnknownFallbacks() throws {
        let json = """
        {
          "provider_id": "future", "provider_name": "Future", "category": "brand_new_category",
          "external_key": "F-1", "short_ref": "F-1", "url": "https://future.example.test/F-1",
          "relation": "imported", "normalized_state": "resolved", "state_label": "Resolved",
          "observed_at": "2026-12-26T16:10:00Z", "visibility": "unknown"
        }
        """
        let ref = try IntegrationsJSONCodec.makeDecoder().decode(ExternalItemRef.self, from: Data(json.utf8))
        XCTAssertEqual(ref.category, .other)
        XCTAssertEqual(ref.category.symbolName, "link")
        XCTAssertEqual(ref.normalizedState, .closed)
        XCTAssertEqual(ref.stateLabel, "Resolved")

        let unknownReason = IntegrationReasonCode(rawValue: "future_error_code")
        let text = IntegrationCopy.reasonMessage(unknownReason, context: ReasonMessageContext(providerName: "Future"))
        XCTAssertEqual(text, "This check failed. The next check tries again.")
    }

    func testHostAllowlistAcceptsGiteaHostWithPortAndRefusesUnverifiedURLs() {
        let github = IntegrationTestFixtures.githubManifest()
        let sentry = IntegrationTestFixtures.sentryManifest()
        let gitea = IntegrationTestFixtures.giteaManifest()

        XCTAssertNotNil(HostAllowlistValidator.validatedHTTPSURL("https://github.com/settings/apps/new", allowlistTemplates: github.hostAllowlistTemplates, configuredHost: nil))
        XCTAssertNil(HostAllowlistValidator.validatedHTTPSURL("http://github.com/settings/apps/new", allowlistTemplates: github.hostAllowlistTemplates, configuredHost: nil))
        XCTAssertNil(HostAllowlistValidator.validatedHTTPSURL("https://user:pass@github.com/settings", allowlistTemplates: github.hostAllowlistTemplates, configuredHost: nil))
        XCTAssertNotNil(HostAllowlistValidator.validatedHTTPSURL("https://us.sentry.io/issues/1", allowlistTemplates: sentry.hostAllowlistTemplates, configuredHost: nil))

        // Gitea host:port support!
        XCTAssertNotNil(HostAllowlistValidator.resolvedSettingsURL(
            template: "https://{host}/user/settings/applications",
            inputs: ["host": "git.nalgrove.home.arpa:3000"],
            manifest: gitea,
            configuredHost: nil
        ))
        // External item URL MUST be refused when neither manifest nor allowedHost is supplied (§E #26)!
        XCTAssertNil(HostAllowlistValidator.validatedExternalItemURL("https://any.example.com/1", manifest: nil, allowedHost: nil))
        XCTAssertNotNil(HostAllowlistValidator.validatedExternalItemURL("https://github.com/acme/sudoku/issues/1", manifest: github))
        XCTAssertNil(HostAllowlistValidator.validatedExternalItemURL("https://evil.example.com/acme/sudoku/issues/1", manifest: github))
    }

    func testSecretShapeDetectorAndRedactedDescriptions() {
        XCTAssertTrue(SecretShapeDetector.looksLikeSecret("ghp_1234567890abcdef1234567890"))
        XCTAssertTrue(SecretShapeDetector.looksLikeSecret("sntrys_abcdef123456"))
        XCTAssertTrue(SecretShapeDetector.looksLikeSecret("Bearer my-secret-token"))
        XCTAssertTrue(SecretShapeDetector.looksLikeSecret(String(repeating: "a", count: 40)))
        XCTAssertFalse(SecretShapeDetector.looksLikeSecret("CHECKLIST_GITHUB_APP"))

        let secret = "ghp_SUPER_SECRET_TOKEN_DO_NOT_LOG"
        let stageReq = CredentialStageRequest(providerID: "github", methodKind: .token, secretPayload: secret)
        XCTAssertFalse(String(describing: stageReq).contains(secret))
        XCTAssertFalse(String(reflecting: stageReq).contains(secret))

        let stageResp = CredentialStageResponse(credentialHandle: "hdl_secret_handle_999")
        XCTAssertFalse(String(describing: stageResp).contains("hdl_secret_handle_999"))
    }
}
