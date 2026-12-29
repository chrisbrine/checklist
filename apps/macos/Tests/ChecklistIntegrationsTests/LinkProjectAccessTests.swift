import AppKit
import SwiftUI
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistIntegrationsSettings
@testable import ChecklistPreferences
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

@MainActor
final class LinkProjectAccessTests: XCTestCase {
    private let source = IntegrationScopeEntry(canonicalID: "team/game", displayName: "Game")
    private let project = IntegrationProjectSummary(id: "p", name: "Game")
    private let account = IntegrationConnection(id: "a", providerID: "github", accountDisplay: "Studio")

    func testCredentialRefusalOnMoreOwnersRevokesPreview() async throws {
        try await checkRejectedPage(owners: true)
    }

    func testCredentialRefusalOnMoreRepositoriesRevokesPreview() async throws {
        try await checkRejectedPage(owners: false)
    }

    func testPickerRefreshesUnselectedAccountBeforeAndAfterChoosingAnotherAccount() async throws {
        let client = FakeIntegrationsClient()
        var other = IntegrationConnection(id: "b", providerID: "github", accountDisplay: "Old account")
        let store = IntegrationsStore(client: client, projects: [project])
        client.overviewResult = .success(.init(connections: [account, other]))
        client.offerOwners("team")
        await store.refresh()
        let model = store.makeLinkProjectViewModel(preselectedProjectID: project.id)
        let window = hostEditor(store, model)
        defer { window.close() }
        for name in ["Second account", "Third account"] {
            other.revision += 1
            other.accountDisplay = name
            client.overviewResult = .success(.init(connections: [account, other]))
            await store.refresh()
            try await waitForUpdate(window) { model.connections == store.activeConnections }
            if name == "Second account" {
                XCTAssertNil(model.selectedConnection)
                model.selectConnection("a")
                try await waitForUpdate(window) { !model.organizations.isEmpty }
            }
            XCTAssertEqual(model.selectedConnection, account)
        }
        model.selectConnection("b")
        XCTAssertEqual(model.selectedConnection, other)
        XCTAssertNil(model.selectedOrganizationID)
        XCTAssertNil(model.selectedScope)
    }

    func testRotatingTheSelectedAccountInvalidatesPreviewAndRequiresReselection() async {
        let client = FakeIntegrationsClient(), model = makeModel(client)
        client.offerOwners("team")
        client.scopesPage = .init(scopes: [source])
        model.selectConnection("a")
        await chooseSource(model)
        var changed = account
        changed.pendingActionCount += 1
        model.refreshAccounts([changed])
        XCTAssertNil(model.saveBlockedReason)
        changed.revision += 1
        model.refreshAccounts([changed])
        XCTAssertNil(model.selectedConnectionID)
        XCTAssertNil(model.selectedOrganizationID)
        XCTAssertNil(model.selectedScope)
        XCTAssertEqual(model.previewState, .idle)
        XCTAssertNotNil(model.saveBlockedReason)
        model.selectConnection("a")
        XCTAssertEqual(model.selectedConnection, changed)
        model.refreshAccounts([])
        XCTAssertNil(model.selectedConnectionID)
        XCTAssertTrue(model.connections.isEmpty)
    }

    func testAccountRefreshResumesAfterUncertainSaveIsResolved() async throws {
        let client = FakeIntegrationsClient(), store = IntegrationsStore(client: client, projects: [project])
        client.offerOwners("team")
        client.scopesPage = .init(scopes: [source])
        client.overviewResult = .success(.init(connections: [account]))
        client.createLinkHandler = { _ in throw IntegrationsClientError.outcomeUnknown(commandID: "pending-link") }
        await store.refresh()
        let model = store.makeLinkProjectViewModel(preselectedProjectID: project.id)
        let window = hostEditor(store, model)
        defer { window.close() }
        model.selectConnection("a")
        try await waitForUpdate(window) { !model.organizations.isEmpty }
        model.selectOrganization("team")
        try await waitForUpdate(window) { !model.scopes.isEmpty }
        model.selectScope(source)
        await model.awaitPreviewForTest()
        _ = await model.save()
        var replacement = account
        replacement.revision += 1
        replacement.accountDisplay = "Replacement"
        client.overviewResult = .success(.init(connections: [replacement]))
        await store.refresh()
        window.contentView?.layoutSubtreeIfNeeded()
        XCTAssertEqual(model.uncertainSaveCommandID, "pending-link")
        XCTAssertEqual(model.selectedConnection, account)
        client.recoveryOutcome = .absent
        _ = await model.checkSaveReceipt()
        try await waitForUpdate(window) { model.connections == [replacement] }
        XCTAssertNil(model.selectedConnectionID)
        XCTAssertNil(model.selectedScope)
        XCTAssertNotNil(model.saveBlockedReason)
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    private func hostEditor(_ store: IntegrationsStore, _ model: LinkProjectViewModel) -> NSWindow {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: ProjectLinkEditor(store: store, model: model))
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 600, height: 640),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        return window
    }

    private func waitForUpdate(_ window: NSWindow, until ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while !ready(), ContinuousClock.now < deadline {
            window.contentView?.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertTrue(ready())
    }

    private func checkRejectedPage(owners: Bool) async throws {
        let reads = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/integration_scopes_list" else { return false }
            reads.add(request.query ?? "")
            reply.json(422, ["error": ["code": "INTEGRATION_CREDENTIAL_VALIDATION_FAILED"]],
                       headers: ["Cache-Control": "no-store"])
            return true
        }
        try await fixture.withSession { _ in
            let api = IntegrationsClientAdapter.makeClient(client: fixture.client, namespace: UUID())
            let client = FakeIntegrationsClient(), saves = Record<CreateLinkRequest>()
            self.configure(client, rejecting: api)
            client.createLinkHandler = { request in
                saves.add(request)
                return .init(id: "link", connectionID: "a", projectID: "p", providerID: "github", scope: request.externalScope)
            }
            let model = self.makeModel(client)
            model.selectConnection("a")
            await self.chooseSource(model)
            if owners { await model.loadOrganizations(append: true) } else { await model.loadScopes(append: true) }
            XCTAssertEqual(reads.values.count, 1)
            XCTAssertEqual(reads.values.first?.contains("organizations_only=true"), owners)
            XCTAssertTrue(reads.values.first?.contains("cursor=next") == true)
            await self.checkBlocked(model)
            XCTAssertTrue(saves.values.isEmpty)
            XCTAssertTrue(client.startedChecks.isEmpty)
            await self.chooseSource(model)
            let saved = await model.save()
            XCTAssertEqual(saved?.externalScope, self.source.canonicalID)
            XCTAssertEqual(saves.values.count, 1)
            XCTAssertEqual(client.startedChecks.count, 1)
        }
    }

    private func configure(_ client: FakeIntegrationsClient, rejecting api: IntegrationsHTTPClient) {
        client.organizationsHandler = { request in
            if request.cursor != nil { return try await api.fetchOrganizations(request) }
            return .init(connectionID: request.connectionID, providerID: "github",
                         organizations: [.init(id: "team", displayName: "Team")], hasMore: true, nextCursor: "next")
        }
        client.scopesHandler = { [source] request in
            if request.cursor != nil { return try await api.fetchScopes(request) }
            return .init(scopes: [source], nextCursor: "next")
        }
    }

    private func makeModel(_ client: FakeIntegrationsClient) -> LinkProjectViewModel {
        LinkProjectViewModel(client: client, config: .init(
            providers: [IntegrationTestFixtures.githubManifest()], connections: [account],
            projects: [project], preselectedProjectID: project.id
        ))
    }

    private func chooseSource(_ model: LinkProjectViewModel) async {
        await model.loadOrganizations()
        model.selectOrganization("team")
        await model.loadScopes()
        XCTAssertNotNil(model.saveBlockedReason)
        model.selectScope(source)
        XCTAssertNotNil(model.saveBlockedReason)
        await model.awaitPreviewForTest()
        XCTAssertNil(model.saveBlockedReason)
    }

    private func checkBlocked(_ model: LinkProjectViewModel) async {
        XCTAssertNotNil(model.organizationsError)
        XCTAssertTrue(model.organizations.isEmpty)
        XCTAssertNil(model.selectedOrganizationID)
        XCTAssertNil(model.nextOrganizationCursor)
        XCTAssertNil(model.nextScopeCursor)
        XCTAssertTrue(model.scopes.isEmpty)
        XCTAssertNil(model.selectedScope)
        XCTAssertEqual(model.previewState, .idle)
        XCTAssertNotNil(model.saveBlockedReason)
        let saved = await model.save()
        XCTAssertNil(saved)
        model.selectOrganization("team")
        model.selectScope(source)
        XCTAssertNil(model.selectedScope)
    }
}
