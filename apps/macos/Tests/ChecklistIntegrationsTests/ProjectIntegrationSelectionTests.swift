import ChecklistTestFixtures
import AppKit
import SwiftUI
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistIntegrationsSettings
@testable import ChecklistPreferences

@MainActor
final class ProjectIntegrationPaneTests: XCTestCase {
    func testProjectPaneReadsOnlyItsOwnDetailsAndStillIdentifiesDuplicates() async {
        let client = FakeIntegrationsClient()
        let requests = Record<String>()
        let account = IntegrationConnection(id: "a", providerID: "github", accountDisplay: "my account")
        let remote = IntegrationLink(id: "link", connectionID: "a", projectID: "other", providerID: "github", scope: "me/game")
        client.overviewResult = .success(.init(connections: [account], links: [remote]))
        client.statusHandler = { id in
            if let id { requests.add(id) }
            return .init()
        }
        let store = IntegrationsStore(client: client, projects: [.init(id: "p", name: "Game")])
        store.detailProjectID = "p"
        await store.refresh()
        XCTAssertTrue(requests.values.isEmpty)
        let model = store.makeLinkProjectViewModel(preselectedProjectID: "p")
        client.offerOwners("me")
        client.scopesPage = .init(scopes: [.init(canonicalID: "me/game", displayName: "Game")])
        model.selectConnection("a")
        await model.loadOrganizations()
        model.selectOrganization("me")
        await model.loadScopes()
        XCTAssertEqual(model.scopes.first?.linkedProjectID, "other")
        XCTAssertTrue(client.startedChecks.isEmpty)
    }


    func testOpeningProjectWithOneAccountStillRequiresAnExplicitChoice() async {
        let client = FakeIntegrationsClient()
        let model = LinkProjectViewModel(client: client, config: .init(
            providers: [IntegrationTestFixtures.githubManifest()],
            connections: [.init(id: "acct", providerID: "github", accountDisplay: "Bot")],
            projects: [.init(id: "p", name: "Project")], preselectedProjectID: "p"
        ))
        XCTAssertNil(model.selectedConnectionID)
        XCTAssertTrue(model.showsAccountPicker)
        model.selectScope(.init(canonicalID: "org/unlisted", displayName: "Unlisted"))
        XCTAssertNil(model.selectedScope)
        XCTAssertEqual(model.previewState, .idle)
    }
}

@MainActor
final class ProjectIntegrationSelectionTests: XCTestCase {
    func testSentryRequiresCurrentOwnerAndSuccessfulPreviewEvenForOnlyNew() async throws {
        let client = FakeIntegrationsClient()
        let requests = Record<ScopesListRequest>(), saves = Record<CreateLinkRequest>()
        let preview = AsyncGate()
        let selected = IntegrationScopeEntry(canonicalID: "studio/game", displayName: "Game")
        client.offerOwners("studio", provider: "sentry")
        client.scopesHandler = { request in
            requests.add(request)
            return .init(scopes: [selected])
        }
        client.previewHandler = { request in
            XCTAssertEqual(request, .init(projectID: "p", connectionID: "a", externalScope: "studio/game"))
            await preview.wait()
            return .init(matchingCount: 17)
        }
        client.createLinkHandler = { request in
            saves.add(request)
            return .init(id: "link", connectionID: "a", projectID: "p", providerID: "sentry", scope: request.externalScope)
        }
        let model = makeModel(client, provider: IntegrationTestFixtures.sentryManifest())
        model.selectConnection("a")
        await model.loadOrganizations()
        XCTAssertEqual(model.organizationLabel, "Organization")
        XCTAssertNil(model.selectedOrganizationID)
        model.selectOrganization("foreign")
        await model.loadScopes()
        XCTAssertTrue(requests.values.isEmpty)
        model.selectOrganization("studio")
        await model.loadScopes()
        XCTAssertEqual(requests.values.first?.organization, "studio")
        XCTAssertEqual(requests.values.first?.projectID, "p")
        XCTAssertNil(model.selectedScope)
        model.checkNowAfterSaving = false
        model.selectStartMode(.onlyNew)
        model.selectScope(selected)
        let early = await model.save()
        XCTAssertNil(early)
        await preview.open()
        await model.awaitPreviewForTest()
        XCTAssertTrue(saves.values.isEmpty)
        XCTAssertNil(model.saveBlockedReason)
        let saved = await model.save()
        XCTAssertEqual(saved?.externalScope, "studio/game")
        XCTAssertEqual(saves.values.map(\.projectID), ["p"])
        XCTAssertEqual(saves.values.first?.startMode, .onlyNew)
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    func testOldAccountDiscoveryCannotResurrectAfterSwitchingBack() async {
        let client = FakeIntegrationsClient()
        let entered = AsyncGate(), release = AsyncGate()
        client.organizationsHandler = { request in
            await entered.open()
            await release.wait()
            return .init(connectionID: request.connectionID, providerID: "github",
                         organizations: [.init(id: "old", displayName: "Old")], hasMore: true, nextCursor: "late")
        }
        let model = makeModel(client)
        model.selectConnection("a")
        let late = Task { await model.loadOrganizations() }
        await entered.wait()
        model.selectConnection("b")
        model.selectConnection("a")
        client.offerOwners("new")
        await model.loadOrganizations()
        await release.open()
        await late.value
        XCTAssertEqual(model.organizations.map(\.id), ["new"])
        XCTAssertNil(model.nextOrganizationCursor)
        XCTAssertNil(model.selectedOrganizationID)
        XCTAssertFalse(model.loadingOrganizations)
    }

    func testOrganizationChangeDropsLateScopesAndOnlyOffersCurrentSuggestions() async {
        let client = FakeIntegrationsClient()
        client.offerOwners("old", "me")
        let entered = AsyncGate(), release = AsyncGate()
        let mine = IntegrationScopeEntry(canonicalID: "me/game", displayName: "My game")
        let old = IntegrationScopeEntry(canonicalID: "old/game", displayName: "Old game")
        let foreign = IntegrationSuggestion(scope: "me/game", reason: "remote", connectionID: "b", projectID: "other")
        client.scopesHandler = { request in
            if request.organization == "old" {
                await entered.open()
                await release.wait()
                throw IntegrationsClientError.accessRefused
            }
            return .init(scopes: [old, mine, mine, .init(canonicalID: "me/x/y", displayName: "Other")],
                         suggestions: [foreign, .init(scope: "old/game", reason: "remote"),
                                       .init(scope: "me/unlisted", reason: "remote"), .init(scope: "me/game", reason: "remote")])
        }
        let model = makeModel(client)
        model.selectConnection("a")
        await model.loadOrganizations()
        model.selectOrganization("old")
        let late = Task { await model.loadScopes() }
        await entered.wait()
        model.selectOrganization("me")
        await model.loadScopes()
        await release.open()
        await late.value
        XCTAssertNil(model.scopesError)
        XCTAssertEqual(model.scopes, [mine])
        XCTAssertEqual(model.suggestions.map(\.scopeCanonicalID), ["me/game"])
        model.applySuggestion(foreign)
        model.selectScope(old)
        XCTAssertNil(model.selectedScope)
        XCTAssertEqual(model.selectedConnectionID, "a")
        XCTAssertEqual(model.selectedProjectID, "p")
    }

    func testChangingOwnerInvalidatesLatePreviewAndQueryChangeDropsSelection() async {
        let client = FakeIntegrationsClient()
        client.offerOwners("me", "team")
        let entered = AsyncGate(), release = AsyncGate(), finished = AsyncGate()
        let mine = IntegrationScopeEntry(canonicalID: "me/game", displayName: "My game")
        let team = IntegrationScopeEntry(canonicalID: "team/game", displayName: "Our game")
        client.scopesPage = .init(scopes: [mine, team], nextCursor: "more")
        client.previewHandler = { request in
            if request.externalScope == "me/game" {
                await entered.open()
                await release.wait()
                await finished.open()
                return .init(matchingCount: 99)
            }
            return .init(matchingCount: 1)
        }
        let model = makeModel(client)
        model.selectConnection("a")
        await model.loadOrganizations()
        model.selectOrganization("me")
        await model.loadScopes()
        model.selectScope(mine)
        await entered.wait()
        model.selectOrganization("team")
        XCTAssertTrue(model.scopes.isEmpty)
        XCTAssertNil(model.nextScopeCursor)
        XCTAssertNil(model.selectedScope)
        XCTAssertEqual(model.previewState, .idle)
        await model.loadScopes()
        model.selectScope(team)
        await model.awaitPreviewForTest()
        await release.open()
        await finished.wait()
        await Task.yield()
        XCTAssertEqual(model.previewState, .loaded(.init(matchingCount: 1)))
        model.scopeSearchQuery = "next"
        XCTAssertNil(model.selectedScope)
        XCTAssertNil(model.nextScopeCursor)
        XCTAssertEqual(model.previewState, .idle)
        XCTAssertNotNil(model.saveBlockedReason)
    }

    func testUnavailableEmptyAndPagedGiteaOwnersAndScopeSearch() async {
        let client = FakeIntegrationsClient(), model = makeModel(client, provider: IntegrationTestFixtures.giteaManifest())
        model.selectConnection("a")
        client.organizationsHandler = { _ in throw IntegrationsClientError.accessRefused }
        await model.loadOrganizations()
        XCTAssertNotNil(model.organizationsError)
        XCTAssertTrue(model.organizations.isEmpty)
        client.organizationsHandler = { request in
            let owner = IntegrationOrganization(id: "me", displayName: "Personal")
            return .init(connectionID: "a", providerID: "gitea", organizations: request.cursor == "after" ? [owner, owner] : [],
                         hasMore: request.cursor == nil, nextCursor: request.cursor == nil ? "after" : nil)
        }
        await model.loadOrganizations()
        XCTAssertNil(model.organizationsError)
        XCTAssertTrue(model.organizations.isEmpty)
        await model.loadOrganizations(append: true)
        XCTAssertEqual(model.organizations.map(\.id), ["me"])
        XCTAssertNil(model.selectedOrganizationID)
        model.selectOrganization("me")
        model.scopeSearchQuery = "game"
        client.scopesHandler = { request in
            XCTAssertEqual(request.organization, "me")
            XCTAssertEqual(request.query, "game")
            if request.cursor == "page2" { return .init(scopes: [.init(canonicalID: "me/game", displayName: "Game")]) }
            return .init(nextCursor: "page2")
        }
        await model.loadScopes()
        await model.loadScopes(append: true)
        XCTAssertEqual(model.scopes.map(\.canonicalID), ["me/game"])
        XCTAssertNil(model.selectedScope)
        XCTAssertNil(model.nextScopeCursor)
    }

    func testDeniedPageClearsReadyPreviewAndFailedPreviewBlocksBothImportChoices() async {
        let client = FakeIntegrationsClient()
        client.offerOwners("me")
        let model = makeModel(client)
        let scope = IntegrationScopeEntry(canonicalID: "me/game", displayName: "Game")
        client.scopesHandler = { request in
            if request.cursor != nil { throw IntegrationsClientError.accessRefused }
            return .init(scopes: [scope], nextCursor: "next")
        }
        model.selectConnection("a")
        await model.loadOrganizations()
        model.selectOrganization("me")
        await model.loadScopes()
        model.selectScope(scope)
        await model.awaitPreviewForTest()
        XCTAssertNil(model.saveBlockedReason)
        await model.loadScopes(append: true)
        XCTAssertNotNil(model.scopesError)
        XCTAssertTrue(model.scopes.isEmpty)
        XCTAssertNil(model.selectedScope)
        XCTAssertEqual(model.previewState, .idle)
        await model.loadScopes()
        client.previewHandler = { _ in throw IntegrationsClientError.accessRefused }
        model.selectScope(scope)
        await model.awaitPreviewForTest()
        XCTAssertNotNil(model.saveBlockedReason)
        model.selectStartMode(.onlyNew)
        await model.awaitPreviewForTest()
        XCTAssertNotNil(model.saveBlockedReason)
        let result = await model.save()
        XCTAssertNil(result)
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    func testNativeSheetRendersWithPersonalOwnerAndUnselectedScope() async {
        let client = FakeIntegrationsClient()
        client.offerOwners("me")
        client.scopesPage = .init(scopes: [.init(canonicalID: "me/test", displayName: "My repository")])
        let model = makeModel(client)
        model.selectConnection("a")
        await model.loadOrganizations()
        model.selectOrganization("me")
        await model.loadScopes()
        let view = NSHostingView(rootView: LinkProjectSheet(model: model) { _ in XCTFail("Unexpected save") })
        XCTAssertEqual(view.fittingSize.width, 600, accuracy: 1)
        XCTAssertNil(model.selectedScope)
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    private func makeModel(_ client: FakeIntegrationsClient,
                           provider: IntegrationProviderManifest = IntegrationTestFixtures.githubManifest()) -> LinkProjectViewModel {
        let accounts = ["a", "b"].map { IntegrationConnection(id: $0, providerID: provider.id, accountDisplay: $0) }
        return LinkProjectViewModel(client: client, config: .init(
            providers: [provider], connections: accounts, projects: [.init(id: "p", name: "Game")], preselectedProjectID: "p"
        ))
    }
}

extension LinkProjectViewModel {
    func awaitPreviewForTest() async {
        let deadline = ContinuousClock.now + .seconds(3)
        while previewState == .loading, ContinuousClock.now < deadline { await Task.yield() }
        XCTAssertNotEqual(previewState, .loading)
    }
}
