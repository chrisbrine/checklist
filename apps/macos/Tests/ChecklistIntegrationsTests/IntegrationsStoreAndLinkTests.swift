@testable import ChecklistIntegrations
@testable import ChecklistTestFixtures
import Foundation
import XCTest

@MainActor
final class IntegrationsStoreAndLinkTests: XCTestCase {
    func testStoreDerivesLinkCountsMergesIntervalSaveAndHandlesFailedCheckCopy() async {
        let client = FakeIntegrationsClient()
        let healthyConn = IntegrationConnection(id: "c-gh", providerID: "github", accountDisplay: "acme-bot", state: .active)
        var revokedWithLinks = IntegrationConnection(id: "c-kept", providerID: "gitea", accountDisplay: "kept-bot", state: .revoked)
        revokedWithLinks.setupMethod = .token
        let revokedNoLinks = IntegrationConnection(id: "c-old", providerID: "gitea", accountDisplay: "old-bot", state: .revoked)

        var link = IntegrationLink(id: "l-1", connectionID: "c-kept", projectID: "p-1", providerID: "gitea", scope: "acme/repo")
        link.epicID = "e-1"
        link.healthState = .needsAttention
        link.lastErrorCode = nil // failed without reasonCode must NOT say "Nothing new" (§B #12)!

        var failedRun = IntegrationCheckRun(id: "r-fail", state: .failed)
        failedRun.counts = CheckRunCounts()
        var initialStatus = IntegrationStatusSnapshot(intervalHours: 48, settingsRevision: 2, pausedRestoreCount: 1)
        initialStatus.lastRun = failedRun
        client.overviewResult = .success(.init(connections: [healthyConn, revokedWithLinks, revokedNoLinks], links: [link]))
        client.statusResult = .success(initialStatus)

        let project = IntegrationProjectSummary(id: "p-1", name: "Sudoku Haven", epics: [.init(id: "e-1", name: "Player reports")])
        let store = IntegrationsStore(client: client, projects: [project], timeZone: IntegrationTestFixtures.vancouverTimeZone)
        await store.refresh()

        // Link count computed from store.links keeps revoked account with links visible (§A #2).
        XCTAssertEqual(store.linkCount(for: "c-kept"), 1)
        XCTAssertEqual(store.visibleConnections.map(\.id), ["c-gh", "c-kept"])
        XCTAssertEqual(store.epicDisplayName(for: link), "Player reports")
        XCTAssertEqual(store.methodDisplayLabel(for: revokedWithLinks), "Token")

        // Failed check with zero counts never reads "Nothing new" (§B #12).
        XCTAssertEqual(IntegrationCopy.lastCheckLine(failedRun), "This check failed. The next check tries again.")
        XCTAssertEqual(
            IntegrationCopy.linkLastResultText(link, accountFailed: false, context: ReasonMessageContext(providerName: "Gitea")),
            "This check failed. The next check tries again."
        )

        // Interval save merges interval + revision without wiping pausedRestoreCount / lastRun (§A #4).
        await store.updateInterval(hours: 72)
        XCTAssertEqual(store.status.intervalHours, 72)
        XCTAssertEqual(store.status.settingsRevision, 3)
        XCTAssertNotNil(store.status.lastRun)
    }

    func testOfflineFirstLoadAggregatedFlagsAndSingleIntervalError() async {
        let client = FakeIntegrationsClient()
        client.providersResult = .failure(IntegrationsClientError.offline)
        client.overviewResult = .failure(IntegrationsClientError.offline)
        client.statusResult = .failure(IntegrationsClientError.offline)

        let store = IntegrationsStore(client: client)
        await store.refresh()

        // Offline first load MUST NOT show "No accounts connected" (§B #7).
        XCTAssertFalse(store.isEmptyState)
        XCTAssertTrue(store.isOfflineFirstLoad)

        // Later section success does NOT erase earlier section's offline/stale flag (§B #8).
        client.providersResult = .success([IntegrationTestFixtures.githubManifest()])
        client.overviewResult = .failure(IntegrationsClientError.offline)
        client.statusResult = .success(IntegrationStatusSnapshot(intervalHours: 48, settingsRevision: 1))
        await store.refresh()
        XCTAssertTrue(store.isStale)

        // Offline interval save puts error ONLY in intervalError, NOT duplicated into actionError (§B #11).
        client.saveSettingsHandler = { _ in throw IntegrationsClientError.offline }
        await store.updateInterval(hours: 24)
        XCTAssertEqual(store.intervalError, "Checklist can’t reach the server. Try again when it reconnects.")
        XCTAssertNil(store.actionError)

        // Canceling custom interval clears intervalError.
        store.showingCustomInterval = true
        store.cancelCustomInterval()
        XCTAssertNil(store.intervalError)
        XCTAssertFalse(store.showingCustomInterval)
    }

    func testLinkViewModelNoSilentProjectSelectionRaceGuardsAndConflictReload() async throws {
        let client = FakeIntegrationsClient()
        let slowScopesGate = AsyncGate()
        client.scopesHandler = { req in
            if req.connectionID == "c-slow" {
                await slowScopesGate.wait()
                return IntegrationScopesPage(scopes: [IntegrationScopeEntry(canonicalID: "old/repo", displayName: "old/repo")])
            }
            return IntegrationScopesPage(scopes: [IntegrationScopeEntry(canonicalID: "new/repo", displayName: "new/repo")])
        }

        let connA = IntegrationConnection(id: "c-slow", providerID: "github", accountDisplay: "bot-a", state: .active)
        let connB = IntegrationConnection(id: "c-fast", providerID: "github", accountDisplay: "bot-b", state: .active)
        let proj = IntegrationProjectSummary(id: "p-1", name: "Sudoku Haven", epics: [.init(id: "e-1", name: "Bugs")])
        let existing = IntegrationLink(id: "l-existing", connectionID: "c-fast", projectID: "p-1", providerID: "github", scope: "new/repo")

        var config = LinkProjectConfig(providers: [IntegrationTestFixtures.githubManifest()], connections: [connA, connB], projects: [proj])
        config.existingLinks = [existing]
        let model = LinkProjectViewModel(client: client, config: config)

        // Project is NOT silently preselected unless opened from a project section (§D #21).
        XCTAssertNil(model.selectedProjectID)
        XCTAssertEqual(model.saveBlockedReason, "Choose a project first.")

        // Race-safe loadScopes: slow reply for c-slow MUST NOT overwrite c-fast (§D #23).
        let slowTask = Task { await model.loadScopes() }
        try await Task.sleep(for: .milliseconds(10))
        model.selectConnection("c-fast")
        await model.loadScopes()
        await slowScopesGate.open()
        await slowTask.value
        XCTAssertEqual(model.scopes.map(\.canonicalID), ["new/repo"])
        // Cross-referenced from existingLinks so "Linked to Sudoku Haven" shows even without server linked_project_id (§A #5).
        XCTAssertEqual(model.scopes.first?.linkedProjectName, "Sudoku Haven")

        // Edit conflict reloads fresh revision from server so re-saving works (§B #13).
        var staleLink = IntegrationLink(id: "l-edit", connectionID: "c-fast", projectID: "p-1", providerID: "github", scope: "acme/sudoku")
        staleLink.revision = 2
        var freshLink = staleLink; freshLink.revision = 4
        client.overviewResult = .success(.init(connections: [connB], links: [freshLink]))
        client.editLinkHandler = { _ in throw IntegrationsClientError.revisionConflict }

        let editModel = LinkProjectViewModel(client: client, config: config, editing: staleLink)
        let result = await editModel.save()
        XCTAssertNil(result)
        XCTAssertEqual(editModel.editingLink?.revision, 4)

        // Uncertain save preserves command ID for Check receipt (§D #24).
        client.editLinkHandler = { _ in throw IntegrationsClientError.outcomeUnknown(commandID: "cmd-save-99") }
        client.recoveryOutcome = .committed
        _ = await editModel.save()
        XCTAssertEqual(editModel.uncertainSaveCommandID, "cmd-save-99")
        let recovered = await editModel.checkSaveReceipt()
        XCTAssertTrue(recovered)
        XCTAssertNil(editModel.uncertainSaveCommandID)
    }

    func testLazyEpicLoadingAndSuggestionVisibilityAndAlreadyLinkedGuard() async throws {
        let client = FakeIntegrationsClient()
        let loadedProjects = Record<String>()
        var linkMissingName = IntegrationLink(id: "l-1", connectionID: "c-gh", projectID: "p-linked", providerID: "github", scope: "acme/linked")
        linkMissingName.epicID = "e-9"
        client.overviewResult = .success(.init(
            connections: [IntegrationConnection(id: "c-gh", providerID: "github", accountDisplay: "bot", state: .active)],
            links: [linkMissingName]
        ))
        let projects = [
            IntegrationProjectSummary(id: "p-linked", name: "Linked"),
            IntegrationProjectSummary(id: "p-other", name: "Unlinked"),
        ]
        let store = IntegrationsStore(client: client, projects: projects) { projectID in
            _ = loadedProjects.add(projectID)
            return [IntegrationEpicSummary(id: "e-9", name: "Resolved Epic")]
        }
        await store.refresh()
        XCTAssertEqual(loadedProjects.values, ["p-linked"])
        XCTAssertEqual(store.epicDisplayName(for: linkMissingName), "Resolved Epic")

        let publicScope = IntegrationScopeEntry(canonicalID: "acme/pub", displayName: "acme/pub", visibility: .public)
        let linkedScope = IntegrationScopeEntry(canonicalID: "acme/linked", displayName: "acme/linked", visibility: .private)
        let sPub = IntegrationSuggestion(scope: "acme/pub", reason: "Matches remote")
        let sLinked = IntegrationSuggestion(scope: "acme/linked", reason: "Already linked")
        let sUnknown = IntegrationSuggestion(scope: "acme/mystery", reason: "Unknown visibility")
        client.scopesHandler = { _ in IntegrationScopesPage(scopes: [publicScope, linkedScope], suggestions: [sPub, sLinked, sUnknown]) }

        let vm = store.makeLinkProjectViewModel(preselectedConnectionID: "c-gh")
        await vm.loadScopes()
        XCTAssertEqual(vm.suggestions.first(where: { $0.scopeCanonicalID == "acme/pub" })?.visibility, .public)
        XCTAssertTrue(vm.suggestions.first(where: { $0.scopeCanonicalID == "acme/linked" })?.isAlreadyLinked == true)

        vm.applySuggestion(vm.suggestions[1]) // already linked -> blocked
        XCTAssertNil(vm.selectedScope)

        vm.applySuggestion(vm.suggestions[0]) // inherits .public from matching scope
        XCTAssertEqual(vm.selectedScopeVisibility, .public)

        vm.applySuggestion(vm.suggestions[2]) // unknown visibility stays .unknown
        XCTAssertEqual(vm.selectedScopeVisibility, .unknown)

        // Selecting p-other triggers lazy load ONLY for p-other.
        vm.selectProject("p-other")
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(loadedProjects.values, ["p-linked", "p-other"])
        XCTAssertEqual(vm.availableEpics.map(\.name), ["Resolved Epic"])
    }

    func testProjectCheckKeepsRunningStateAcrossUnscopedRefreshUntilFinished() async {
        let client = FakeIntegrationsClient()
        let isRunning = Record<Bool>()
        _ = isRunning.add(true)
        client.statusHandler = { projectID in
            var snap = IntegrationStatusSnapshot(intervalHours: 48, settingsRevision: 2)
            if projectID == "p-1", isRunning.values.last == true {
                var run = IntegrationCheckRun(id: "run-proj", state: .running)
                run.scopeKind = .project; run.projectID = "p-1"; run.linksDone = 1; run.linksTotal = 2
                snap.activeRun = run
            }
            return snap
        }
        let store = IntegrationsStore(client: client, projects: [.init(id: "p-1", name: "Sudoku")])
        await store.startProjectCheck(projectID: "p-1")
        XCTAssertTrue(store.isProjectCoveredByActiveCheck("p-1"))

        // Simulated SSE refresh while project check is still running keeps project active state.
        await store.refresh()
        XCTAssertTrue(store.isProjectCoveredByActiveCheck("p-1"))
        XCTAssertEqual(store.activeProjectRuns["p-1"]?.linksDone, 1)

        // Once project check completes, next SSE refresh clears active project run.
        _ = isRunning.add(false)
        await store.refresh()
        XCTAssertFalse(store.isProjectCoveredByActiveCheck("p-1"))
        XCTAssertNil(store.activeProjectRuns["p-1"])
    }

    func testAccountSwitchClearsSuggestionsAndHostAwareDuplicateDetection() async {
        let client = FakeIntegrationsClient()
        var giteaA = IntegrationConnection(id: "c-a", providerID: "gitea", accountDisplay: "bot-a", state: .active)
        giteaA.host = "git-a.example.com:3443"
        var giteaB = IntegrationConnection(id: "c-b", providerID: "gitea", accountDisplay: "bot-b", state: .active)
        giteaB.host = "git-b.example.com:3443"

        var existingOnA = IntegrationLink(id: "l-a", connectionID: "c-a", projectID: "p-1", providerID: "gitea", scope: "fleet/app")
        existingOnA.host = "git-a.example.com:3443"

        client.scopesHandler = { req in
            if req.connectionID == "c-a" {
                var s = IntegrationScopeEntry(canonicalID: "fleet/app", displayName: "fleet/app", visibility: .private)
                s.host = "git-a.example.com:3443"
                return IntegrationScopesPage(scopes: [s], suggestions: [.init(scope: "fleet/app", reason: "git_remote_exact")])
            }
            var s = IntegrationScopeEntry(canonicalID: "fleet/app", displayName: "fleet/app", visibility: .private)
            s.host = "git-b.example.com:3443"
            return IntegrationScopesPage(scopes: [s], suggestions: [])
        }
        var config = LinkProjectConfig(
            providers: [IntegrationTestFixtures.giteaManifest()], connections: [giteaA, giteaB],
            projects: [.init(id: "p-1", name: "Proj 1")], preselectedConnectionID: "c-a"
        )
        config.existingLinks = [existingOnA]
        let vm = LinkProjectViewModel(client: client, config: config)
        await vm.loadScopes()
        XCTAssertTrue(vm.scopes.first?.isAlreadyLinked == true)
        XCTAssertEqual(vm.suggestions.count, 1)

        // Switching accounts clears suggestions immediately and different host is NOT flagged as duplicate.
        vm.selectConnection("c-b")
        XCTAssertTrue(vm.suggestions.isEmpty)
        await vm.loadScopes()
        XCTAssertTrue(vm.suggestions.isEmpty)
        XCTAssertFalse(vm.scopes.first?.isAlreadyLinked == true)
    }

    func testPlainEnglishSuggestionReasonsNoRawServerMessagesAndNoVaultSecretNames() {
        XCTAssertEqual(IntegrationCopy.suggestionReasonText("git_remote_exact"), "Matches this project’s Git remote")
        XCTAssertEqual(IntegrationCopy.suggestionReasonText("workspace_slug"), "Matches this project’s name")
        XCTAssertEqual(IntegrationCopy.suggestionReasonText("some_future_snake_code"), "Suggested for this project")

        let unknownRefusal = IntegrationsClientError.refused(
            status: 400, code: "INTERNAL_SQL_STATE", message: "pg: raw stack trace 0xdeadbeef", details: .init()
        )
        let msg = IntegrationCopy.clientErrorMessage(unknownRefusal)
        XCTAssertFalse(msg.contains("pg:"))
        XCTAssertFalse(msg.contains("deadbeef"))

        let vaultMsg = IntegrationCopy.reasonMessage(.vaultUnavailable, context: ReasonMessageContext(providerName: "Gitea"))
        XCTAssertEqual(vaultMsg, "The saved credential is unavailable in your vault. Reconnect this account or check your vault setup.")
    }
}

@MainActor
final class IntegrationsProjectCheckProgressTests: XCTestCase {
    func testExternallyStartedProjectCheckAndCheckAfterSavingEnterActiveProgress() async {
        let client = FakeIntegrationsClient()
        let link = IntegrationLink(id: "l-ext", connectionID: "c-1", projectID: "p-ext", providerID: "github", scope: "acme/ext")
        client.overviewResult = .success(.init(
            connections: [IntegrationConnection(id: "c-1", providerID: "github", accountDisplay: "bot", state: .active)],
            links: [link]
        ))
        client.statusHandler = { projectID in
            var snap = IntegrationStatusSnapshot(intervalHours: 48)
            if projectID == "p-ext" {
                var run = IntegrationCheckRun(id: "run-ext", scopeKind: .project, projectID: "p-ext", state: .running)
                run.linksTotal = 1; run.linksDone = 0; run.currentScope = "acme/ext"
                snap.activeRun = run
            }
            return snap
        }

        // Externally started project check (never initiated locally) is discovered via linked project IDs on refresh.
        let store = IntegrationsStore(client: client, projects: [.init(id: "p-ext", name: "External Proj")])
        await store.refresh()
        XCTAssertTrue(store.isProjectCoveredByActiveCheck("p-ext"))
        XCTAssertEqual(store.displayedActiveRuns.map(\.id), ["run-ext"])

        // Check now after saving records the started project run immediately so Settings shows active progress.
        let vm = LinkProjectViewModel(
            client: client,
            config: LinkProjectConfig(
                providers: [IntegrationTestFixtures.githubManifest()],
                connections: [IntegrationConnection(id: "c-1", providerID: "github", accountDisplay: "bot", state: .active)],
                projects: [.init(id: "p-new", name: "New Proj")],
                preselectedProjectID: "p-new", preselectedConnectionID: "c-1"
            )
        )
        vm.selectScope(.init(canonicalID: "acme/new", displayName: "acme/new", visibility: .private))
        vm.selectStartMode(.onlyNew)
        vm.checkNowAfterSaving = true
        let saved = await vm.save()
        XCTAssertNotNil(saved)
        XCTAssertEqual(vm.startedCheckRun?.projectID, "p-new")
        if let started = vm.startedCheckRun {
            store.recordStartedProjectCheck(projectID: started.projectID, runID: started.runID)
        }
        XCTAssertTrue(store.isProjectCoveredByActiveCheck("p-new"))
        XCTAssertEqual(Set(store.displayedActiveRuns.compactMap(\.projectID)), ["p-ext", "p-new"])
    }
}

private actor AsyncGate {
    private var released = false
    private var waiters: [CheckedContinuation<Void, Never>] = []
    func wait() async {
        if released { return }
        await withCheckedContinuation { waiters.append($0) }
    }
    func open() {
        released = true
        let pending = waiters; waiters.removeAll()
        for waiter in pending { waiter.resume() }
    }
}
