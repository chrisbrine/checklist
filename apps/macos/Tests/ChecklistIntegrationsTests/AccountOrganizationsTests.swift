import Foundation
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistTestFixtures

@MainActor
final class AccountOrganizationsTests: XCTestCase {
    func testSentryLegacyMethodNeedsNoOrganizationAndVaultCanRetryFailedDiscovery() async {
        let client = FakeIntegrationsClient()
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.sentryManifest()])
        model.selectMethod(index: 0)
        XCTAssertTrue(model.currentMethod?.inputs.isEmpty == true)
        XCTAssertNil(model.resolvedSettingsPageURL)
        model.ephemeralToken = "fixture"
        await model.submitCredential()
        XCTAssertEqual(client.stagedRequests.map(\.methodKind), [.token])
        XCTAssertEqual(model.organizations, .unavailable)
        model.selectMethod(index: 1)
        model.vaultSecretName = "FIXTURE_NAME"
        await model.submitCredential()
        XCTAssertEqual(client.connectRequests.last?.setupMethod, .vaultReference)
        guard case .connected = model.outcome else { return XCTFail("Failed discovery undid authorization") }
        XCTAssertEqual(model.organizations, .unavailable)
        client.offerOwners("studio", "studio", provider: "sentry")
        await model.loadAccountOrganizations()
        XCTAssertEqual(model.organizations, .loaded([.init(id: "studio", displayName: "studio")]))
        XCTAssertEqual(client.connectRequests.count, 2)
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    func testRejectsMixedAccountsWrongProviderAndBrokenOrLoopingCursors() async {
        for problem in ["other account", "other provider", "cycle", "missing", "denied"] {
            let client = FakeIntegrationsClient(), reads = Record<ScopesListRequest>()
            client.organizationsHandler = { request in
                let index = reads.add(request)
                if index == 1 {
                    return .init(connectionID: request.connectionID, providerID: "github",
                                 organizations: [.init(id: "first", displayName: "First")], hasMore: true, nextCursor: "next")
                }
                if problem == "denied" { throw IntegrationsClientError.accessRefused }
                return .init(connectionID: problem == "other account" ? "wrong" : request.connectionID,
                             providerID: problem == "other provider" ? "sentry" : "github",
                             hasMore: problem == "cycle" || problem == "missing", nextCursor: problem == "cycle" ? "next" : nil)
            }
            let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
            model.selectMethod(index: 1)
            model.ephemeralToken = "fixture"
            await model.submitCredential()
            XCTAssertEqual(model.organizations, .unavailable)
            XCTAssertEqual(reads.values.count, 2)
            XCTAssertEqual(client.connectRequests.count, 1)
        }
    }

    func testLatePageDoesNotRestoreRowsOrContinueAfterLockOrAccountChange() async {
        let client = FakeIntegrationsClient(), entered = AsyncGate(), release = AsyncGate()
        let reads = Record<ScopesListRequest>()
        client.organizationsHandler = { request in
            reads.add(request)
            await entered.open()
            await release.wait()
            return .init(connectionID: request.connectionID, providerID: "github",
                         organizations: [.init(id: "old", displayName: "Old")], hasMore: true, nextCursor: "old")
        }
        let github = IntegrationTestFixtures.githubManifest()
        let model = AddAccountViewModel(client: client, providers: [github, IntegrationTestFixtures.sentryManifest()])
        model.selectProvider(github)
        model.selectMethod(index: 1)
        model.ephemeralToken = "fixture"
        let submission = Task { await model.submitCredential() }
        await entered.wait()
        XCTAssertEqual(model.organizations, .loading)
        model.handleDismissOrLock()
        model.selectProvider(IntegrationTestFixtures.sentryManifest())
        await release.open()
        await submission.value
        XCTAssertEqual(model.organizations, .idle)
        XCTAssertEqual(model.outcome, .idle)
        XCTAssertEqual(reads.values.count, 1)
    }

    func testGitHubAppDiscoversOnlyOnceInstallationIsConfirmed() async {
        let client = FakeIntegrationsClient(), reads = Record<ScopesListRequest>()
        client.organizationsHandler = { request in
            reads.add(request)
            return .init(connectionID: request.connectionID, providerID: "github")
        }
        client.connectHandler = { _ in
            var account = IntegrationConnection(id: "id", providerID: "github", accountDisplay: "App", state: .needsAttention)
            account.reasonCode = .installationMissing
            return .init(connection: account, installURL: "https://github.com/apps/fixture/installations/new")
        }
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()],
                                        config: .init(receiverFactory: { FakeLoopbackReceiver() }))
        model.selectMethod(index: 0)
        XCTAssertTrue(model.currentMethod?.inputs.isEmpty == true)
        await model.submitCredential()
        XCTAssertTrue(reads.values.isEmpty)
        await model.verifyAppInstallation()
        XCTAssertEqual(reads.values.map(\.connectionID), ["id"])
        XCTAssertEqual(model.organizations, .loaded([]))
    }

    func testRecoveryUsesExactAccountFromReceiptNeverGuessesOneFromList() async {
        let reads = Record<IntegrationsReadRequest>()
        let client = IntegrationsHTTPClient(bridge: .init(
            read: { request in
                reads.add(request)
                return Data(#"{"connection_id":"new","provider_id":"github","organizations":[],"has_more":false}"#.utf8)
            },
            stageCredential: { _ in throw IntegrationsClientError.invalidResponse },
            command: { _ in throw IntegrationsClientError.invalidResponse },
            recoverCommand: { id in
                let success = #"{"data":{"connection":{"id":"new","provider_id":"github","state":"active","account_display":"Me"}}}"#
                return .init(commandID: id, outcome: "succeeded", data: Data((id == "known" ? success : "{}").utf8))
            }
        ))
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
        for command in ["unknown", "known"] {
            model.outcome = .lostReply(commandID: command, message: "", methodKind: .token)
            await model.checkLostReplyReceipt()
            XCTAssertEqual(model.organizations, command == "known" ? .loaded([]) : .idle)
        }
        XCTAssertEqual(reads.values.count, 1)
        XCTAssertTrue(reads.values.first?.queryItems.contains(.init(name: "connection_id", value: "new")) == true)
    }
}
