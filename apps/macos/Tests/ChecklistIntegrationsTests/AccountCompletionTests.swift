import AppKit
import SwiftUI
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistTestFixtures

@MainActor
final class AccountCompletionTests: XCTestCase {
    func testConnectedWizardOnlyFinishesAndPointsToProjectSettings() async throws {
        let account = IntegrationConnection(id: "acct", providerID: "github", accountDisplay: "Game studio")
        try await checkCompletion(.connected(connection: account, scopeCount: 1))
    }

    func testRecoveredConnectionHasTheSameFinishAction() async throws {
        try await checkCompletion(.recoveredSuccess("Connected."))
    }

    func testLockDuringReceiptWithoutAccountOffersOnlyDone() async throws {
        let entered = AsyncGate(), release = AsyncGate()
        let client = IntegrationsHTTPClient(bridge: .init(
            read: { _ in XCTFail("Missing account identity"); throw IntegrationsClientError.invalidResponse },
            stageCredential: { _ in throw IntegrationsClientError.invalidResponse },
            command: { _ in throw IntegrationsClientError.invalidResponse },
            recoverCommand: { id in
                await entered.open()
                await release.wait()
                return .init(commandID: id, outcome: "committed", data: Data("{}".utf8))
            }
        ))
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
        model.outcome = .lostReply(commandID: "original", message: "", methodKind: .token)
        let receipt = Task { await model.checkLostReplyReceipt() }
        await entered.wait()
        model.handleDismissOrLock()
        await release.open()
        await receipt.value
        guard case .recoveredSuccess = model.outcome else { return XCTFail("Expected a confirmed write") }
        XCTAssertEqual(model.organizations, .idle)
        try await checkDoneButton(model)
    }

    func testWizardOpensApprovalOnlyOnPressAndKeepsThePollHandleOutOfView() async throws {
        let client = FakeIntegrationsClient(), opened = Record<URL>()
        let reply = """
        {"credential_handle":"","expires_at":"2099-01-01T00:00:00Z","oauth":{"status":"pending",
        "poll_handle":"private-fixture","user_code":"CODE-TEST","interval":60}}
        """
        client.stageResult = .success(try IntegrationsJSONCodec.makeDecoder().decode(CredentialStageResponse.self, from: Data(reply.utf8)))
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()],
                                        config: .init(openURL: { opened.add($0) }))
        let wizard = AddAccountWizardSheet(model: model) { _ in XCTFail("Unexpected completion") }
        let (window, host) = show(wizard)
        defer { model.handleDismissOrLock(); publishElements(false); window.close() }
        try await wait { button("Authorize with GitHub", in: host) != nil }
        XCTAssertTrue(opened.values.isEmpty)
        let start = try XCTUnwrap(button("Authorize with GitHub", in: host))
        _ = (start as AnyObject).accessibilityPerformPress()
        try await wait { labels(in: host).contains("CODE-TEST") }
        let text = labels(in: host)
        XCTAssertTrue(text.contains("CODE-TEST"))
        XCTAssertTrue(text.contains { $0.contains("private repository contents") && $0.contains("read:org") })
        XCTAssertFalse(text.contains { $0.contains("private-fixture") })
        XCTAssertEqual(opened.values.map(\.absoluteString), ["https://github.com/login/device"])
        let cancel = try XCTUnwrap(button("Cancel", in: host))
        _ = (cancel as AnyObject).accessibilityPerformPress()
        try await wait { model.deviceCode == nil }
        XCTAssertNil(model.deviceCode)
        XCTAssertNil(model.deviceTask)
    }

    func testConnectedInventoryPagesWithoutGlobalSelection() async throws {
        let providers = [
            (IntegrationTestFixtures.githubManifest(), "Accessible repositories"),
            (IntegrationTestFixtures.sentryManifest(), "Accessible Sentry projects"),
            (IntegrationTestFixtures.giteaManifest(), "Accessible repositories"),
            (IntegrationTestFixtures.syntheticFourthProviderManifest(), "Accessible boards")
        ]
        for (provider, heading) in providers {
            let client = FakeIntegrationsClient(), reads = Record<ScopesListRequest>()
            client.scopesHandler = { request in
                reads.add(request)
                let first = request.cursor == nil
                var page = IntegrationScopesPage(scopes: [
                    .init(canonicalID: first ? "one/source" : "two/source", displayName: "Source")
                ], nextCursor: first ? "next" : nil)
                page.connectionID = request.connectionID
                page.providerID = provider.id
                page.hasMore = first
                return page
            }
            let model = AddAccountViewModel(client: client, providers: [provider])
            let account = IntegrationConnection(id: "acct", providerID: provider.id, accountDisplay: "Studio")
            client.offerOwners("one", provider: provider.id)
            await model.connected(.init(connection: account))
            let (window, host) = show(AddAccountWizardSheet(model: model) { _ in XCTFail("Unexpected completion") })
            defer { publishElements(false); window.close() }
            try await wait { labels(in: host).contains("one/source") }
            XCTAssertTrue(labels(in: host).contains(heading))
            XCTAssertTrue(labels(in: host).contains(provider.organizationHeading))
            let more = try XCTUnwrap(button("Load more", in: host))
            _ = (more as AnyObject).accessibilityPerformPress()
            try await wait { labels(in: host).contains("two/source") }
            XCTAssertEqual(reads.values.map(\.cursor), [nil, "next"])
            XCTAssertTrue(reads.values.allSatisfy { $0.organization == nil && $0.projectID == nil && $0.gitRemotes.isEmpty })
            XCTAssertNotNil(button("Done", in: host))
            XCTAssertTrue(client.connectRequests.isEmpty)
            model.handleDismissOrLock()
            try await wait { !labels(in: host).contains("one/source") }
        }
    }

    private func labels(in host: NSView) -> [String] {
        accessibilityElements(host).flatMap { node in
            ["accessibilityLabel", "accessibilityTitle", "accessibilityValue"].compactMap { read($0, node) as? String }
        }
    }

    private func button(_ name: String, in host: NSView) -> NSObject? {
        accessibilityElements(host).first { node in
            read("accessibilityRole", node) as? String == NSAccessibility.Role.button.rawValue &&
            ["accessibilityTitle", "accessibilityLabel"].contains { read($0, node) as? String == name }
        }
    }

    private func show(_ wizard: AddAccountWizardSheet) -> (NSWindow, NSView) {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: wizard)
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 580, height: 360),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        publishElements(true)
        host.layoutSubtreeIfNeeded()
        return (window, host)
    }

    private func checkCompletion(_ outcome: AccountValidationOutcome) async throws {
        let client = FakeIntegrationsClient()
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
        model.outcome = outcome
        try await checkDoneButton(model)
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    private func checkDoneButton(_ model: AddAccountViewModel) async throws {
        var completions: [Bool] = []
        let wizard = AddAccountWizardSheet(model: model) { completions.append($0) }
        let (window, host) = show(wizard)
        defer { publishElements(false); window.close() }

        try await wait { button("Done", in: host) != nil }
        let elements = accessibilityElements(host)
        let buttons = elements.filter { read("accessibilityRole", $0) as? String == NSAccessibility.Role.button.rawValue }
        let text = labels(in: host)
        XCTAssertTrue(text.contains { $0.contains("Project Settings → Work → Integrations") }, "\(text)")
        XCTAssertEqual(buttons.count, 1, "\(text)")
        let done = try XCTUnwrap(button("Done", in: host), "\(text)")
        XCTAssertTrue(completions.isEmpty)
        _ = (done as AnyObject).accessibilityPerformPress()
        try await wait { !completions.isEmpty }
        XCTAssertEqual(completions, [false])
    }

    private func wait(until ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while !ready(), ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(20)) }
    }

    private func publishElements(_ enabled: Bool) {
        NSApplication.shared.perform(NSSelectorFromString("accessibilitySetValue:forAttribute:"),
                                     with: NSNumber(value: enabled), with: "AXEnhancedUserInterface" as NSString)
    }

    private func accessibilityElements(_ root: NSView) -> [NSObject] {
        var elements: [NSObject] = [], pending: [NSObject] = [root]
        while let node = pending.popLast(), elements.count < 200 {
            elements.append(node)
            pending.append(contentsOf: read("accessibilityChildren", node) as? [NSObject] ?? [])
        }
        return elements
    }

    private func read(_ key: String, _ node: NSObject) -> Any? {
        guard node.responds(to: NSSelectorFromString(key)) else { return nil }
        return node.value(forKey: key)
    }
}
