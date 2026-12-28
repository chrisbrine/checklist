import Foundation
import XCTest
@testable import ChecklistIntegrations

@MainActor
final class ProviderPluginTests: XCTestCase {
    func testFourthProviderUsesRegistryForSetupDiscoveryAndProjectSelection() async throws {
        let client = FakeIntegrationsClient()
        let provider = IntegrationTestFixtures.syntheticFourthProviderManifest()
        client.providersResult = .success([IntegrationTestFixtures.giteaManifest(), provider])
        client.offerOwners("team", provider: provider.id)
        let store = IntegrationsStore(client: client, projects: [.init(id: "p", name: "Studio")])
        await store.refresh()
        let wizard = store.makeAddAccountViewModel()
        XCTAssertEqual(wizard.step, .chooseProvider)
        wizard.selectProvider(provider)
        XCTAssertFalse(wizard.usesDeviceAuthorization)
        XCTAssertEqual(wizard.resolvedSettingsPageURL?.absoluteString, "https://tracker.example.test/settings/keys")
        wizard.ephemeralToken = "fixture"
        await wizard.submitCredential()
        XCTAssertEqual(client.stagedRequests.map(\.methodKind), [.token])
        XCTAssertEqual(wizard.organizations, .loaded([.init(id: "team", displayName: "team")]))
        guard case .connected(let account, _) = wizard.outcome else { return XCTFail("Expected connected account") }

        client.overviewResult = .success(.init(connections: [account]))
        await store.refresh()
        let picker = store.makeLinkProjectViewModel(preselectedProjectID: "p")
        picker.selectConnection(account.id)
        await picker.loadOrganizations()
        picker.selectOrganization("team")
        client.scopesHandler = { request in
            XCTAssertEqual(request.organization, "team")
            XCTAssertEqual(request.projectID, "p")
            return .init(scopes: [.init(canonicalID: "team/board", displayName: "Board")])
        }
        await picker.loadScopes()
        picker.selectScope(try XCTUnwrap(picker.scopes.first))
        await picker.awaitPreviewForTest()
        XCTAssertEqual(picker.selectedScope?.canonicalID, "team/board")
        XCTAssertNil(picker.saveBlockedReason)
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    func testRegistryCanWithholdOAuthWithoutDisablingDiscovery() async {
        var github = IntegrationTestFixtures.githubManifest()
        github.credentialKinds.removeAll { $0 == "oauth_token" }
        let client = FakeIntegrationsClient()
        client.offerOwners("studio")
        let model = AddAccountViewModel(client: client, providers: [github])
        model.selectProvider(IntegrationTestFixtures.githubManifest())
        XCTAssertNil(model.deviceProvider)
        XCTAssertEqual(model.currentMethod?.kind, .appFlow)
        model.selectMethod(index: 1)
        model.ephemeralToken = "fixture"
        await model.submitCredential()
        XCTAssertEqual(model.organizations, .loaded([.init(id: "studio", displayName: "studio")]))
        XCTAssertEqual(client.stagedRequests.map(\.methodKind), [.token])
    }

    func testDisabledMissingAndNonIntakeProvidersCannotDiscoverSources() async {
        var disabled = IntegrationTestFixtures.githubManifest()
        disabled.enabled = false
        var provider = IntegrationTestFixtures.syntheticFourthProviderManifest()
        provider.capabilities.intake = false
        let client = FakeIntegrationsClient()
        client.organizationsHandler = { _ in
            XCTFail("Unexpected discovery")
            throw IntegrationsClientError.featureUnavailable
        }
        let model = AddAccountViewModel(client: client, providers: [disabled, provider])
        model.selectProvider(disabled)
        model.selectProvider(IntegrationTestFixtures.sentryManifest())
        XCTAssertEqual(model.selectedProvider, provider)
        model.ephemeralToken = "fixture"
        await model.submitCredential()
        XCTAssertEqual(model.organizations, .idle)

        let accounts = [disabled.id, provider.id, "missing"].map {
            IntegrationConnection(id: $0, providerID: $0, accountDisplay: "Studio")
        }
        let picker = LinkProjectViewModel(client: client, config: .init(
            providers: [provider, disabled], connections: accounts, projects: [.init(id: "p", name: "Studio")],
            preselectedProjectID: "p", preselectedConnectionID: provider.id
        ))
        XCTAssertTrue(picker.connections.isEmpty)
        picker.refreshAccounts(accounts)
        XCTAssertTrue(picker.connections.isEmpty)
        await picker.loadOrganizations()
    }

    func testUnknownProviderCannotInheritDeviceOrAppSetupAndKeepsRequiredInputs() async {
        var provider = IntegrationTestFixtures.syntheticFourthProviderManifest()
        provider.credentialKinds.append("oauth_token")
        provider.setupMethods.insert(.init(kind: .appFlow, label: "App", attribution: "Example"), at: 0)
        provider.setupMethods[1].inputs = [.init(id: "org", label: "Organization", required: true)]
        provider.setupMethods[1].settingsPage?.urlTemplate = "https://other.example.test/new"
        let client = FakeIntegrationsClient()
        let model = AddAccountViewModel(client: client, providers: [provider],
                                        config: .init(openURL: { _ in XCTFail("Unexpected URL") }))
        XCTAssertNil(model.deviceProvider)
        XCTAssertNotNil(model.connectBlockedReason)
        await model.startAppFlow()
        XCTAssertEqual(model.appFlowPhase, .ready)
        model.selectMethod(index: 1)
        model.ephemeralToken = "fixture"
        XCTAssertEqual(model.connectBlockedReason, "Enter organization first.")
        XCTAssertNil(model.resolvedSettingsPageURL)
        await model.submitCredential()
        XCTAssertTrue(client.stagedRequests.isEmpty)
    }

    func testLoopbackFormUsesOnlyTrustedSignInAndManifestDestinations() throws {
        let action = try XCTUnwrap(URL(string: "https://github.com/settings/apps/new"))
        let html = LoopbackOAuthValidator.manifestFormHTML(actionURL: action, manifestJSON: "{}")
        XCTAssertTrue(html.contains(#"href="https://github.com/login""#))
        XCTAssertTrue(html.contains("Continue to GitHub"))
        let other = action.appendingPathComponent("unregistered")
        XCTAssertTrue(LoopbackOAuthValidator.manifestFormHTML(actionURL: other, manifestJSON: "{}").isEmpty)
    }

    func testAppRegistrationRequiresPinnedPathEvenOnAllowedHost() async {
        let client = FakeIntegrationsClient()
        client.appFlowStartResult = .success(.init(manifestURL: "https://github.com/other",
                                                   manifestJSON: "{}", appName: "Fixture"))
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()],
                                        config: .init(openURL: { _ in XCTFail("Unexpected URL") },
                                                      receiverFactory: { FakeLoopbackReceiver() }))
        model.selectMethod(index: 0)
        await model.startAppFlow()
        guard case .failed = model.appFlowPhase else { return XCTFail("Expected rejected URL") }
        XCTAssertTrue(client.stagedRequests.isEmpty)
    }
}
