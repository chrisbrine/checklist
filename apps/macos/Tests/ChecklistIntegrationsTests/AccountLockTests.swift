import Foundation
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistTestFixtures

private struct GatedAccountClient: Sendable {
    let entered = AsyncGate(), release = AsyncGate()
    let commands = Record<String>(), receipts = Record<String>(), stages = Record<Int>(), reads = Record<String>()

    func client(holdReceipt: Bool, result: String) -> IntegrationsHTTPClient {
        let account = Data(#"{"connection":{"id":"saved","provider_id":"github","account_display":"Me","state":"active"}}"#.utf8)
        return .init(bridge: .init(
            read: { _ in
                reads.add("organizations")
                return Data(#"{"connection_id":"saved","provider_id":"github","organizations":[],"has_more":false}"#.utf8)
            },
            stageCredential: { _ in
                if stages.add(1) == 1 {
                    return Data("""
                    {"credential_handle":"","expires_at":"2099-01-01T00:00:00Z","oauth":{"status":"pending",
                    "poll_handle":"fixture","user_code":"TEST-CODE","interval":5}}
                    """.utf8)
                }
                return Data(#"{"credential_handle":"staged","expires_at":"2099-01-01T00:00:00Z"}"#.utf8)
            },
            command: { request in
                commands.add(request.method)
                if !holdReceipt { await suspend() }
                return .init(commandID: "original", outcome: holdReceipt ? "unknown" : result, data: account)
            },
            recoverCommand: { id in
                if receipts.add(id) == 1 && holdReceipt {
                    await suspend()
                    if result == "offline" { throw IntegrationsClientError.offline }
                    return .init(commandID: id, outcome: result, data: account)
                }
                return .init(commandID: id, outcome: "committed", data: account)
            }
        ))
    }

    private func suspend() async {
        await entered.open()
        await release.wait()
    }
}

@MainActor
final class AccountLockTests: XCTestCase {
    func testLockDuringFinalWriteRetainsBothCommittedAndUnknownResults() async {
        for result in ["committed", "unknown"] { await checkLock(holdReceipt: false, result: result) }
    }

    func testLockDuringReceiptCheckRetainsIdentityUntilReconciled() async {
        for result in ["committed", "unknown", "offline"] { await checkLock(holdReceipt: true, result: result) }
    }

    func testDismissalOrSwitchAfterLockIgnoresLateCommandResults() async {
        for holdReceipt in [false, true] {
            let api = GatedAccountClient()
            let model = wizard(api.client(holdReceipt: holdReceipt, result: "committed"))
            let work = Task {
                await model.submitCredential()
                if holdReceipt { await model.checkLostReplyReceipt() }
            }
            await api.entered.wait()
            model.handleDismissOrLock()
            if holdReceipt { model.selectProvider(IntegrationTestFixtures.sentryManifest()) }
            else { model.handleDismissOrLock(dismissing: true) }
            await api.release.open()
            await work.value
            XCTAssertEqual(model.outcome, .idle)
            XCTAssertEqual(model.organizations, .idle)
            XCTAssertTrue(api.reads.values.isEmpty)
            XCTAssertNil(model.deviceCode)
        }
    }

    private func checkLock(holdReceipt: Bool, result: String) async {
        let api = GatedAccountClient()
        let model = wizard(api.client(holdReceipt: holdReceipt, result: result))
        let work = Task {
            await model.submitCredential()
            if holdReceipt { await model.checkLostReplyReceipt() }
        }
        await api.entered.wait()
        model.handleDismissOrLock()
        XCTAssertNotNil(model.connectBlockedReason)
        XCTAssertNil(model.deviceCode)
        XCTAssertTrue(model.ephemeralToken.isEmpty)
        await api.release.open()
        await work.value
        if result != "committed" {
            guard case .lostReply(let id, _, .token) = model.outcome else { return XCTFail("Missing receipt action") }
            XCTAssertEqual(id, "original")
            XCTAssertNotNil(model.connectBlockedReason)
            await model.checkLostReplyReceipt()
        }
        guard case .connected(let account, _) = model.outcome else { return XCTFail("Expected the original connection") }
        XCTAssertEqual(account.id, "saved")
        if result == "committed" {
            XCTAssertEqual(model.organizations, .unavailable)
            XCTAssertTrue(api.reads.values.isEmpty)
            await model.loadAccountOrganizations()
        }
        XCTAssertEqual(model.organizations, .loaded([]))
        let checks = (holdReceipt ? 1 : 0) + (result == "committed" ? 0 : 1)
        XCTAssertEqual(api.receipts.values, Array(repeating: "original", count: checks))
        XCTAssertEqual(api.commands.values, ["integration_connect"])
        XCTAssertEqual(api.stages.values.count, 2)
        XCTAssertEqual(api.reads.values.count, 1)
    }

    func testLockDuringDiscoveryDropsPageAndAllowsFreshReadOnSameAccount() async {
        let client = FakeIntegrationsClient(), started = AsyncGate(), release = AsyncGate()
        let reads = Record<String>()
        client.organizationsHandler = { request in
            reads.add(request.connectionID)
            await started.open()
            await release.wait()
            return .init(connectionID: request.connectionID, providerID: "github",
                         organizations: [.init(id: "old", displayName: "Old")], hasMore: true, nextCursor: "stale")
        }
        let model = wizard(client)
        let loading = Task { await model.connected(confirmed) }
        await started.wait()
        model.handleDismissOrLock()
        await release.open()
        await loading.value
        XCTAssertEqual(model.organizations, .unavailable)
        XCTAssertEqual(reads.values, ["saved"])
        await verifyRetry(model, client)
    }

    func testLockPreservesRetryAfterFailureAndHidesPreviouslyLoadedRows() async {
        let client = FakeIntegrationsClient(), model = wizard(client)
        await model.connected(confirmed)
        XCTAssertEqual(model.organizations, .unavailable)
        for _ in 0..<2 {
            model.handleDismissOrLock()
            XCTAssertEqual(model.organizations, .unavailable)
            await verifyRetry(model, client)
        }
    }

    private func verifyRetry(_ model: AddAccountViewModel, _ client: FakeIntegrationsClient) async {
        client.offerOwners("fresh")
        await model.loadAccountOrganizations()
        XCTAssertEqual(model.organizations, .loaded([.init(id: "fresh", displayName: "fresh")]))
        XCTAssertTrue(client.connectRequests.isEmpty)
        XCTAssertTrue(client.stagedRequests.isEmpty)
    }

    private var confirmed: ConnectAccountResponse {
        .init(connection: .init(id: "saved", providerID: "github", accountDisplay: "Me"))
    }

    private func wizard(_ client: any IntegrationsClientProtocol) -> AddAccountViewModel {
        let github = IntegrationTestFixtures.githubManifest()
        let model = AddAccountViewModel(client: client, providers: [github, IntegrationTestFixtures.sentryManifest()])
        model.selectProvider(github)
        model.waitForPoll = { _ in }
        return model
    }
}
