import Foundation
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistTestFixtures

@MainActor
final class AccountDeviceAuthorizationTests: XCTestCase {
    func testFirstChoiceUsesDeviceAuthorizationWithoutAccountInputsOnOlderServers() async {
        for provider in [IntegrationTestFixtures.githubManifest(), IntegrationTestFixtures.sentryManifest()] {
            let client = FakeIntegrationsClient()
            client.stageResult = .failure(IntegrationsClientError.featureUnavailable)
            let model = AddAccountViewModel(client: client, providers: [provider], config: .init(receiverFactory: { FakeLoopbackReceiver() }))
            XCTAssertNil(model.connectBlockedReason)
            XCTAssertTrue(model.currentMethod?.inputs.isEmpty ?? true)
            await model.submitCredential()
            XCTAssertEqual(client.stagedRequests.map { $0.methodKind.rawValue }, ["oauth_start"])
            XCTAssertEqual(client.stagedRequests.first?.secretPayload, "start")
            XCTAssertTrue(client.connectRequests.isEmpty)
            guard case .failed(let message) = model.outcome else { XCTFail("Expected setup guidance"); continue }
            XCTAssertTrue(message.contains("Token"))
        }
    }

    func testUnconfiguredEdgeAcceptsOnlyPublicClientIDForOneAttempt() async {
        for provider in [IntegrationTestFixtures.githubManifest(), IntegrationTestFixtures.sentryManifest()] {
            let wire = AuthorizationWire()
            let client = wire.client(provider.id) { _ in Data("""
                {"credential_handle":"","oauth":{"status":"unavailable"}}
                """.utf8) }
            let model = AddAccountViewModel(client: client, providers: [provider])
            await model.submitCredential()
            XCTAssertTrue(model.needsDeviceClientID)
            for value in ["", "ghp_fixture", "client id", String(repeating: "a", count: 65)] {
                model.deviceClientID = value
                XCTAssertNotNil(model.connectBlockedReason)
                XCTAssertNil(model.beginDeviceAuthorization())
            }
            model.deviceClientID = "fixture123"
            await model.submitCredential()
            XCTAssertEqual(wire.stages.values.compactMap { $0["secret_payload"] }, ["start", "start:fixture123"])
            XCTAssertTrue(model.deviceClientID.isEmpty)
            XCTAssertTrue(wire.commands.values.isEmpty)
            model.deviceClientID = "fixture123"
            model.handleDismissOrLock()
            XCTAssertFalse(model.needsDeviceClientID)
            XCTAssertTrue(model.deviceClientID.isEmpty)
        }
    }

    func testDeviceRegistrationFailuresExplainRecoveryWithoutOpeningOrConnecting() async {
        for (status, hint) in [("device_flow_disabled", "flow is off"), ("invalid_client", "rejected the client ID"),
                               ("registration_rejected", "Enable Device Flow")] {
            let wire = AuthorizationWire()
            let client = wire.client { step in
                let reason = step == 1 ? "unavailable" : status
                return Data("""
                {"credential_handle":"","oauth":{"status":"\(reason)","error_description":"private"}}
                """.utf8)
            }
            let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()],
                                            config: .init(openURL: { _ in XCTFail("Unexpected URL") }))
            await model.submitCredential()
            model.deviceClientID = "fixture123"
            await model.submitCredential()
            guard case .failed(let message) = model.outcome else { return XCTFail("Expected setup help") }
            XCTAssertTrue(message.contains(hint))
            XCTAssertFalse(message.contains("private") || message.contains("fixture123"))
            XCTAssertEqual(model.deviceClientID, status == "device_flow_disabled" ? "fixture123" : "")
            XCTAssertNil(model.deviceCode)
            XCTAssertEqual(wire.stages.values.count, 2)
            XCTAssertTrue(wire.commands.values.isEmpty)
            model.handleDismissOrLock()
            XCTAssertEqual(model.deviceClientID, "")
        }
    }

    func testGitHubRetryAfterEnablingDeviceFlowReusesPublicIDOnlyOnPress() async {
        let wire = AuthorizationWire(), urls = Record<URL>()
        let client = wire.client { step in
            switch step {
            case 1: return Data(#"{"credential_handle":"","oauth":{"status":"device_flow_disabled"}}"#.utf8)
            case 2: return AuthorizationWire.pending()
            default: return AuthorizationWire.success
            }
        }
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()],
                                        config: .init(openURL: { urls.add($0) }))
        model.waitForPoll = { _ in }
        model.needsDeviceClientID = true
        model.deviceClientID = "fixture123"
        await model.submitCredential()
        XCTAssertTrue(urls.values.isEmpty)
        XCTAssertTrue(wire.commands.values.isEmpty)
        XCTAssertNil(model.connectBlockedReason)
        await model.submitCredential()
        XCTAssertEqual(wire.stages.values.compactMap { $0["secret_payload"] }, ["start:fixture123", "start:fixture123", "opaque"])
        XCTAssertEqual(urls.values.map(\.absoluteString), ["https://github.com/login/device"])
        XCTAssertEqual(wire.commands.values.count, 1)
        XCTAssertTrue(model.deviceClientID.isEmpty)
    }

    func testTokenFallbackDiscoversAllOrganizationPagesWithoutProjectOrSelection() async {
        let client = FakeIntegrationsClient(), reads = Record<ScopesListRequest>()
        client.organizationsHandler = { request in
            reads.add(request)
            let first = request.cursor == nil
            return .init(connectionID: request.connectionID, providerID: "github",
                         organizations: [.init(id: first ? "a" : "b", displayName: "Studio")],
                         hasMore: first, nextCursor: first ? "next" : nil)
        }
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
        model.selectMethod(index: 1)
        model.ephemeralToken = "fixture"
        await model.submitCredential()
        XCTAssertEqual(client.connectRequests.first?.setupMethod, .token)
        XCTAssertEqual(reads.values.map(\.cursor), [nil, "next"])
        XCTAssertTrue(reads.values.allSatisfy { $0.projectID == nil && $0.organization == nil && $0.gitRemotes.isEmpty })
    }
}

private struct AuthorizationWire: Sendable {
    let stages = Record<[String: String]>()
    let commands = Record<IntegrationsCommandRequest>()
    let reads = Record<IntegrationsReadRequest>()

    func client(
        _ provider: String = "github", reply: @escaping @Sendable (Int) async throws -> Data
    ) -> IntegrationsHTTPClient {
        .init(bridge: .init(
            read: { request in
                reads.add(request)
                return Data("""
                {"connection_id":"id","provider_id":"\(provider)","organizations":[{"id":"me","display_name":"Me"}],"has_more":false}
                """.utf8)
            },
            stageCredential: { body in
                let request = try JSONDecoder().decode([String: String].self, from: body)
                return try await reply(stages.add(request))
            },
            command: { request in
                commands.add(request)
                let result = """
                {"data":{"connection":{"id":"id","provider_id":"\(provider)","account_display":"Me","state":"active"}}}
                """
                return .init(commandID: "ok", outcome: "succeeded", data: Data(result.utf8))
            }
        ))
    }

    static func pending(_ delay: Int = 5, handle: String = "opaque", expires: Date = .now.addingTimeInterval(300)) -> Data {
        let timestamp = Date.ISO8601FormatStyle(includingFractionalSeconds: true).format(expires)
        return Data("""
        {"data":{"credential_handle":"","expires_at":"\(timestamp)","oauth":{"status":"pending","interval":\(delay),
        "user_code":"ABCD-WXYZ","poll_handle":"\(handle)","verification_uri":"https://wrong.invalid/"}}}
        """.utf8)
    }

    static let success = Data(#"{"credential_handle":"staged","expires_at":"2099-03-01T00:00:00Z"}"#.utf8)
}

extension AccountDeviceAuthorizationTests {
    func testEphemeralRequestAndReplyDiagnosticsRedactBothCodes() async throws {
        let wire = AuthorizationWire()
        let client = wire.client { _ in AuthorizationWire.pending() }
        let request = CredentialStageRequest(providerID: "github", methodKind: .oauthPoll, secretPayload: "opaque")
        let response = try await client.stageCredential(request)
        let pending = try XCTUnwrap(response.oauth)
        let text = "\(request) \(response) \(pending) \(String(reflecting: request)) \(String(reflecting: response)) \(String(reflecting: pending))"
        XCTAssertFalse(text.contains("opaque"))
        XCTAssertFalse(text.contains("ABCD-WXYZ"))
    }

    func testGitHubPollsAtUpdatedIntervalsThenUsesOnlyStagedHandleAndReadsAccounts() async throws {
        let wire = AuthorizationWire(), urls = Record<URL>(), delays = Record<Int>(), messages = Record<String>()
        let client = wire.client { step in
            switch step {
            case 1: return AuthorizationWire.pending()
            case 2: return AuthorizationWire.pending(10, handle: "rotated")
            default: return AuthorizationWire.success
            }
        }
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()],
                                        config: .init(openURL: { urls.add($0) }, announce: { messages.add($0) }))
        model.waitForPoll = { delays.add($0) }
        XCTAssertTrue(model.usesDeviceAuthorization)
        XCTAssertTrue(wire.stages.values.isEmpty)
        await model.submitCredential()
        XCTAssertEqual(urls.values.map(\.absoluteString), ["https://github.com/login/device"])
        XCTAssertEqual(delays.values, [5, 10])
        XCTAssertEqual(wire.stages.values.compactMap { $0["method_kind"] }, ["oauth_start", "oauth_poll", "oauth_poll"])
        XCTAssertEqual(wire.stages.values.compactMap { $0["secret_payload"] }, ["start", "opaque", "rotated"])
        XCTAssertNil(model.deviceCode)
        XCTAssertNil(model.deviceTask)
        XCTAssertEqual(messages.values, ["Connected as Me."])
        XCTAssertEqual(wire.commands.values.map(\.method), ["integration_connect"])
        let command = try XCTUnwrap(wire.commands.values.first)
        XCTAssertEqual(try JSONDecoder().decode([String: String].self, from: command.arguments),
                       ["provider_id": "github", "setup_method": "token", "credential_handle": "staged", "host": "api.github.com"])
        XCTAssertEqual(wire.reads.values.count, 1)
        XCTAssertEqual(model.organizations, .loaded([.init(id: "me", displayName: "Me")]))
    }

    func testSentryPublicApplicationIDLeadsToDeviceApprovalOnlyInSentry() async {
        let wire = AuthorizationWire(), urls = Record<URL>()
        let client = wire.client("sentry") { step in
            switch step {
            case 1: return Data(#"{"credential_handle":"","oauth":{"status":"unavailable"}}"#.utf8)
            case 2: return AuthorizationWire.pending()
            default: return AuthorizationWire.success
            }
        }
        let sentry = IntegrationTestFixtures.sentryManifest()
        let model = AddAccountViewModel(client: client, providers: [sentry, IntegrationTestFixtures.githubManifest()],
                                        config: .init(openURL: { urls.add($0) }))
        model.selectProvider(sentry)
        model.waitForPoll = { _ in }
        await model.submitCredential()
        XCTAssertEqual(model.deviceProvider?.applications.url.absoluteString, "https://sentry.io/settings/account/api/applications/")
        XCTAssertTrue(model.needsDeviceClientID)
        let publicID = String(repeating: "09abcdef", count: 8)
        XCTAssertTrue(SecretShapeDetector.looksLikeSecret(publicID))
        model.deviceClientID = publicID
        XCTAssertNil(model.connectBlockedReason)
        await model.submitCredential()
        XCTAssertEqual(wire.stages.values.compactMap { $0["secret_payload"] }, ["start", "start:" + publicID, "opaque"])
        XCTAssertEqual(urls.values.map(\.absoluteString), ["https://sentry.io/oauth/device/"])
        XCTAssertEqual(wire.commands.values.map(\.method), ["integration_connect"])
        XCTAssertTrue(model.deviceClientID.isEmpty)
        model.selectProvider(IntegrationTestFixtures.githubManifest())
        model.needsDeviceClientID = true
        model.deviceClientID = publicID
        XCTAssertNotNil(model.connectBlockedReason)
    }

    func testSentryEditUsesRevisionAndHandleAndReconnectMakesNewAccount() async throws {
        for state in [ConnectionState.active, .revoked] {
            let wire = AuthorizationWire(), urls = Record<URL>()
            let client = wire.client("sentry") { $0 == 1 ? AuthorizationWire.pending() : AuthorizationWire.success }
            var account = IntegrationConnection(id: "id", providerID: "sentry", accountDisplay: "Me", state: state)
            account.credentialKind = "oauth_token"
            account.setupMethod = .token
            account.revision = 8
            let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.sentryManifest()],
                                            config: .init(editing: account, preferredMethod: .token, openURL: { urls.add($0) }))
            model.waitForPoll = { _ in }
            XCTAssertTrue(model.usesDeviceAuthorization)
            await model.submitCredential()
            XCTAssertEqual(urls.values.map(\.absoluteString), ["https://sentry.io/oauth/device/"])
            let command = try XCTUnwrap(wire.commands.values.first)
            if state == .active {
                XCTAssertEqual(command.method, "integration_connection_edit")
                let body = try XCTUnwrap(JSONSerialization.jsonObject(with: command.arguments) as? [String: Any])
                XCTAssertEqual(body["connection_id"] as? String, "id")
                XCTAssertEqual(body["expected_revision"] as? Int, 8)
                XCTAssertEqual(body["credential_handle"] as? String, "staged")
                XCTAssertNil(body["setup_method"])
            } else { XCTAssertEqual(command.method, "integration_connect") }
            XCTAssertEqual(wire.reads.values.count, 1)
        }
    }

    func testTerminalRepliesAndMalformedPendingStopWithoutOpeningOrConnecting() async {
        let replies = [
            (#"{"status":"unavailable"}"#, "setup"),
            (#"{"status":"expired"}"#, "expired"),
            (#"{"status":"denied"}"#, "declined"),
            (#"{"status":"pending","poll_handle":"opaque","interval":1}"#, "Try again"),
            (#"{"status":"pending","poll_handle":"SAME-CODE","user_code":"SAME-CODE","interval":1}"#, "Try again")
        ]
        for (oauth, expected) in replies {
            let wire = AuthorizationWire()
            let client = wire.client { _ in Data("""
                {"credential_handle":"","expires_at":"2099-01-01T00:00:00Z","oauth":\(oauth)}
                """.utf8) }
            let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.sentryManifest()],
                                            config: .init(openURL: { _ in XCTFail("Unexpected URL") }))
            await model.submitCredential()
            guard case .failed(let message) = model.outcome else { XCTFail("Expected failure"); continue }
            XCTAssertTrue(message.contains(expected))
            XCTAssertNil(model.deviceCode)
            XCTAssertEqual(wire.stages.values.count, 1)
            XCTAssertTrue(wire.commands.values.isEmpty)
        }
    }

    func testLockBackAndMethodChangesRejectLatePollSuccessAndClearCode() async throws {
        for action in 0...2 {
            let wire = AuthorizationWire(), held = AsyncGate(), release = AsyncGate()
            let client = wire.client { step in
                if step == 1 { return AuthorizationWire.pending() }
                await held.open()
                await release.wait()
                return AuthorizationWire.success
            }
            let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
            model.waitForPoll = { _ in }
            let task = try XCTUnwrap(model.beginDeviceAuthorization())
            await held.wait()
            XCTAssertEqual(model.deviceCode, "ABCD-WXYZ")
            XCTAssertNil(model.beginDeviceAuthorization())
            switch action {
            case 0: model.handleDismissOrLock()
            case 1: model.selectMethod(index: 1)
            default: model.goBackToProviders()
            }
            XCTAssertNil(model.deviceCode)
            await release.open()
            await task.value
            XCTAssertEqual(model.outcome, .idle)
            XCTAssertTrue(wire.commands.values.isEmpty)
            XCTAssertEqual(wire.stages.values.count, 2)
        }
    }

    func testExpiryDuringWaitStopsBeforeFirstPoll() async {
        let wire = AuthorizationWire()
        let client = wire.client { _ in AuthorizationWire.pending(10, expires: .now.addingTimeInterval(0.3)) }
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
        await model.submitCredential()
        guard case .failed(let message) = model.outcome else { return XCTFail("Expected expired code") }
        XCTAssertTrue(message.contains("expired"))
        XCTAssertNil(model.deviceCode)
        XCTAssertEqual(wire.stages.values.count, 1)
        XCTAssertTrue(wire.commands.values.isEmpty)
    }

    func testDeniedPollAndExpiredOrReusedHandlesNeverBecomeCredentials() async {
        let replies = [
            #"{"credential_handle":"","expires_at":"2000-01-01T00:00:00Z","oauth":{"status":"denied"}}"#,
            #"{"credential_handle":"expired","expires_at":"2000-01-01T00:00:00Z"}"#,
            #"{"credential_handle":"opaque","expires_at":"2099-01-01T00:00:00Z"}"#
        ]
        for reply in replies {
            let wire = AuthorizationWire()
            let client = wire.client { $0 == 1 ? AuthorizationWire.pending() : Data(reply.utf8) }
            let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
            model.waitForPoll = { _ in }
            await model.submitCredential()
            guard case .failed(let message) = model.outcome else { return XCTFail("Expected a closed authorization") }
            if reply.contains("denied") { XCTAssertTrue(message.contains("declined")) }
            XCTAssertEqual(wire.stages.values.count, 2)
            XCTAssertNil(model.deviceCode)
            XCTAssertTrue(wire.commands.values.isEmpty)
        }
    }

    func testReconnectPassesConnectionIDOnlyOnStartAndSavedClientRejectionAllowsReplacement() async throws {
        let wire = AuthorizationWire(), urls = Record<URL>()
        let client = wire.client("github") { step in
            switch step {
            case 1: return Data(#"{"credential_handle":"","oauth":{"status":"invalid_client"},"editable_client_id":true}"#.utf8)
            case 2: return AuthorizationWire.pending()
            default: return AuthorizationWire.success
            }
        }
        var account = IntegrationConnection(id: "conn-gh-1", providerID: "github", accountDisplay: "@chris", state: .needsAttention)
        account.credentialKind = "oauth_token"; account.setupMethod = .token; account.revision = 4
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()],
                                        config: .init(editing: account, openURL: { urls.add($0) }))
        model.waitForPoll = { _ in }
        await model.submitCredential()
        XCTAssertTrue(model.needsDeviceClientID)
        guard case .failed(let firstMsg) = model.outcome else { return XCTFail("Expected client ID rejection") }
        XCTAssertTrue(firstMsg.contains("rejected the client ID"))
        model.deviceClientID = "Ov23liReplacement1"
        await model.submitCredential()
        XCTAssertEqual(wire.stages.values.map { $0["connection_id"] }, ["conn-gh-1", "conn-gh-1", nil])
        XCTAssertEqual(wire.stages.values.compactMap { $0["secret_payload"] }, ["start", "start:Ov23liReplacement1", "opaque"])
        XCTAssertEqual(urls.values.map(\.absoluteString), ["https://github.com/login/device"])
        XCTAssertEqual(wire.commands.values.map(\.method), ["integration_connection_edit"])
    }

    func testSavedDeviceFlowDisabledOffersRetryAndReplacementWhileEnvPinnedStaysLocked() async {
        let editableWire = AuthorizationWire()
        let editableClient = editableWire.client("github") { _ in
            Data(#"{"credential_handle":"","oauth":{"status":"device_flow_disabled"},"editable_client_id":true}"#.utf8)
        }
        let editableModel = AddAccountViewModel(client: editableClient, providers: [IntegrationTestFixtures.githubManifest()])
        await editableModel.submitCredential()
        XCTAssertFalse(editableModel.needsDeviceClientID)
        XCTAssertTrue(editableModel.canReplaceSavedDeviceClientID)
        XCTAssertNil(editableModel.connectBlockedReason)
        guard case .failed(let flowMsg) = editableModel.outcome else { return XCTFail("Expected device flow guidance") }
        XCTAssertTrue(flowMsg.contains("flow is off"))
        editableModel.chooseDifferentDeviceClientID()
        XCTAssertTrue(editableModel.needsDeviceClientID)
        XCTAssertFalse(editableModel.canReplaceSavedDeviceClientID)

        let pinnedWire = AuthorizationWire()
        let pinnedClient = pinnedWire.client("github") { _ in
            Data(#"{"credential_handle":"","oauth":{"status":"invalid_client"}}"#.utf8)
        }
        let pinnedModel = AddAccountViewModel(client: pinnedClient, providers: [IntegrationTestFixtures.githubManifest()])
        await pinnedModel.submitCredential()
        XCTAssertFalse(pinnedModel.needsDeviceClientID)
        XCTAssertFalse(pinnedModel.canReplaceSavedDeviceClientID)
        guard case .failed(let pinnedMsg) = pinnedModel.outcome else { return XCTFail("Expected server registration error") }
        XCTAssertTrue(pinnedMsg.contains("server’s OAuth registration"))
    }
}
