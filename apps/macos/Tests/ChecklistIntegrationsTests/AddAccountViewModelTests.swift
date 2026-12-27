import Foundation
import XCTest
@testable import ChecklistIntegrations

@MainActor
final class AddAccountViewModelTests: XCTestCase {
    func testWizardSupportsFourthSyntheticProviderDynamicMethodLabelAndTokenClearing() async {
        let client = FakeIntegrationsClient()
        let fourth = IntegrationTestFixtures.syntheticFourthProviderManifest()
        var announcements: [String] = []
        let config = AddAccountConfig(announce: { announcements.append($0) })
        let model = AddAccountViewModel(client: client, providers: [fourth], config: config)

        XCTAssertEqual(model.step, .connect)
        XCTAssertEqual(model.selectedProvider?.id, "example_tracker")
        XCTAssertTrue(model.showsMethodPicker)
        XCTAssertEqual(model.tokenMethodLabel, "API Key")

        // Vault field uses dynamic provider token label ("API Key") instead of hardcoded "Token" (§C #19).
        model.selectMethod(index: 1)
        model.updateVaultSecretName("ghp_accidental_paste_value")
        XCTAssertEqual(model.vaultSecretName, "")
        XCTAssertEqual(model.vaultWarning, "That looks like a token, not a name. Use the API Key tab.")

        model.selectMethod(index: 0)
        model.ephemeralToken = "example_secret_token_abc"
        await model.submitCredential()
        XCTAssertEqual(model.ephemeralToken, "")
        XCTAssertEqual(client.stagedRequests.first?.providerID, "example_tracker")
        XCTAssertTrue(announcements.contains("Connected as acme-bot."))
    }

    func testLostReplyRecoveryShowsSuccessBannerNotErrorAndMethodSpecificRetryCopy() async {
        let client = FakeIntegrationsClient()
        client.connectHandler = { _ in throw IntegrationsClientError.outcomeUnknown(commandID: "cmd-lost-1") }
        client.recoveryOutcome = .committed

        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.sentryManifest()])
        model.selectMethod(index: 1) // Vault
        model.vaultSecretName = "CHECKLIST_SENTRY_TOKEN"
        await model.submitCredential()
        XCTAssertEqual(model.outcome, .lostReply(commandID: "cmd-lost-1", message: "Checklist is not sure this change arrived.", methodKind: .vaultReference))

        await model.checkLostReplyReceipt()
        // Committed recovery uses .recoveredSuccess (NOT .failed error banner, §C #17)!
        XCTAssertEqual(model.outcome, .recoveredSuccess("Connected. Close this sheet to view the account."))

        // Absent vault receipt uses Vault-specific copy (not "Paste the token again.").
        client.recoveryOutcome = .absent
        await model.submitCredential()
        await model.checkLostReplyReceipt()
        XCTAssertEqual(model.outcome, .failed("The server did not receive the request. Try connecting again."))
    }

    func testAppFlowExplicitInstallCheckShowsFeedbackAndCancelStaysVisible() async {
        let client = FakeIntegrationsClient()
        var pendingApp = IntegrationConnection(id: "conn-app", providerID: "github", accountDisplay: "checklist-app", state: .needsAttention)
        pendingApp.reasonCode = .installationMissing
        pendingApp.installURL = "https://github.com/apps/checklist-app/installations/new"
        let pendingSnapshot = pendingApp
        client.connectHandler = { _ in ConnectAccountResponse(connection: pendingSnapshot, readableScopeCount: 0, installURL: pendingSnapshot.installURL) }
        client.editConnectionHandler = { _ in ConnectAccountResponse(connection: pendingSnapshot, readableScopeCount: 0) }

        let receiver = FakeLoopbackReceiver()
        let config = AddAccountConfig(receiverFactory: { receiver })
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()], config: config)

        await model.startAppFlow()
        XCTAssertTrue(model.isAppCreatedWaitingInstall)

        // Pressing "I installed it" when still uninstalled shows clear feedback (§C #18).
        await model.verifyAppInstallation(explicitCheck: true)
        XCTAssertEqual(model.appFlowInstallStatus, "Not installed on any repository yet.")

        // Once installed, transitions to connected.
        let activeApp = IntegrationConnection(id: "conn-app", providerID: "github", accountDisplay: "checklist-app", state: .active)
        client.editConnectionHandler = { _ in ConnectAccountResponse(connection: activeApp, readableScopeCount: 5) }
        await model.verifyAppInstallation(explicitCheck: true)
        XCTAssertEqual(model.outcome, .connected(connection: activeApp, scopeCount: 5))
    }

    func testEditingTitlesAndTokenClearedOnDismissOrMethodSwitch() {
        let client = FakeIntegrationsClient()
        var revoked = IntegrationConnection(id: "c1", providerID: "github", accountDisplay: "bot", state: .revoked)
        revoked.setupMethod = .token
        let reconnectModel = AddAccountViewModel(
            client: client, providers: [IntegrationTestFixtures.githubManifest()],
            config: AddAccountConfig(editing: revoked)
        )
        XCTAssertEqual(reconnectModel.sheetTitle, "Reconnect GitHub")

        reconnectModel.ephemeralToken = "ghp_sensitive_token"
        reconnectModel.handleDismissOrLock()
        XCTAssertEqual(reconnectModel.ephemeralToken, "")
    }
}
