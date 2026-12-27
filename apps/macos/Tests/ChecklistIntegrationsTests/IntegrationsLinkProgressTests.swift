import Foundation
import XCTest
@testable import ChecklistIntegrations
@testable import ChecklistPreferences

@MainActor
final class IntegrationsLinkProgressTests: XCTestCase {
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

        let store = IntegrationsStore(client: client, projects: [.init(id: "p-ext", name: "External Proj")])
        await store.refresh()
        XCTAssertTrue(store.isProjectCoveredByActiveCheck("p-ext"))
        XCTAssertEqual(store.displayedActiveRuns.map(\.id), ["run-ext"])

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

    func testProjectSwitchClearsAndDropsLateSuggestionsAndSendsGitRemotes() async throws {
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("cl756-git-\(UUID().uuidString)")
        let gitDir = tmp.appendingPathComponent(".git")
        try FileManager.default.createDirectory(at: gitDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }
        try "[remote \"origin\"]\n\turl = https://github.com/acme/project-b.git\n".write(
            to: gitDir.appendingPathComponent("config"), atomically: true, encoding: .utf8
        )

        let gateA = AsyncGate()
        let recordedRemotes = LockedList<[String]>()
        let client = FakeIntegrationsClient()
        client.scopesHandler = { req in
            recordedRemotes.append(req.gitRemotes)
            if req.projectID == "p-a" {
                await gateA.wait()
                return IntegrationScopesPage(
                    scopes: [.init(canonicalID: "acme/project-a", displayName: "acme/project-a")],
                    suggestions: [.init(scope: "acme/project-a", reason: "workspace_slug")]
                )
            }
            let sugs: [IntegrationSuggestion] = req.gitRemotes.contains("origin=https://github.com/acme/project-b.git")
                ? [.init(scope: "acme/project-b", reason: "git_remote_exact")] : []
            return IntegrationScopesPage(
                scopes: [.init(canonicalID: "acme/project-b", displayName: "acme/project-b")],
                suggestions: sugs
            )
        }

        let vm = makeGitHubLinkVM(
            client: client,
            projects: [.init(id: "p-a", name: "Project A"), .init(id: "p-b", name: "Project B", workspacePath: tmp.path)],
            projectID: "p-a"
        )
        let loadA = Task { await vm.loadScopes() }
        try await Task.sleep(for: .milliseconds(25))

        vm.selectProject("p-b")
        XCTAssertTrue(vm.suggestions.isEmpty)
        await vm.loadScopes()
        XCTAssertEqual(vm.suggestions.map(\.scopeCanonicalID), ["acme/project-b"])
        XCTAssertTrue(recordedRemotes.snapshot().contains(["origin=https://github.com/acme/project-b.git"]))

        await gateA.open()
        await loadA.value
        XCTAssertEqual(vm.suggestions.map(\.scopeCanonicalID), ["acme/project-b"])
    }

    func testPreviewTextSubtractsAlreadyImportedAppliesCapAndPreservesLowerBound() {
        let issue = DisplayNoun(singular: "issue", plural: "issues")
        let partial = IntegrationCopy.previewText(
            .init(matchingCount: 18, isLowerBound: false, alreadyImported: 2, perRunCap: 25),
            startMode: .allOpen, itemNoun: issue
        )
        XCTAssertTrue(partial.contains("16 new Draft tickets"))
        XCTAssertTrue(partial.contains("2 already imported"))

        let allImported = IntegrationCopy.previewText(
            .init(matchingCount: 5, isLowerBound: false, alreadyImported: 5, perRunCap: 25),
            startMode: .allOpen, itemNoun: issue
        )
        XCTAssertTrue(allImported.contains("0 new Draft tickets"))
        XCTAssertTrue(allImported.contains("All 5 open issues are already imported"))

        let capped = IntegrationCopy.previewText(
            .init(matchingCount: 42, isLowerBound: false, alreadyImported: 2, perRunCap: 25),
            startMode: .allOpen, itemNoun: issue
        )
        XCTAssertTrue(capped.contains("40 new Draft tickets"))
        XCTAssertTrue(capped.contains("first check takes 25"))
        XCTAssertTrue(capped.contains("15 queued"))

        let lowerBound = IntegrationCopy.previewText(
            .init(matchingCount: 50, isLowerBound: true, alreadyImported: 4, perRunCap: 25),
            startMode: .allOpen, itemNoun: issue
        )
        XCTAssertTrue(lowerBound.contains("at least 46 new Draft tickets"))

        // `.onlyNew` with `isLowerBound == true` must qualify lower bounds rather than claiming exact totals.
        let onlyNewLowerAllImported = IntegrationCopy.previewText(
            .init(matchingCount: 100, isLowerBound: true, alreadyImported: 100, perRunCap: 25),
            startMode: .onlyNew, itemNoun: issue
        )
        XCTAssertTrue(onlyNewLowerAllImported.contains("0 Draft tickets"))
        XCTAssertTrue(onlyNewLowerAllImported.contains("at least 100 open issues checked are already imported"))
        XCTAssertTrue(onlyNewLowerAllImported.contains("more open issues may exist"))

        let onlyNewLowerPartial = IntegrationCopy.previewText(
            .init(matchingCount: 100, isLowerBound: true, alreadyImported: 90, perRunCap: 25),
            startMode: .onlyNew, itemNoun: issue
        )
        XCTAssertTrue(onlyNewLowerPartial.contains("0 Draft tickets"))
        XCTAssertTrue(onlyNewLowerPartial.contains("at least 10 open issues left out"))
        XCTAssertTrue(onlyNewLowerPartial.contains("90 already imported"))

        // `.onlyNew` with `isLowerBound == false` preserves exact wording.
        let onlyNewExact = IntegrationCopy.previewText(
            .init(matchingCount: 12, isLowerBound: false, alreadyImported: 2, perRunCap: 25),
            startMode: .onlyNew, itemNoun: issue
        )
        XCTAssertEqual(onlyNewExact, "Creates no tickets now. 10 open issues are left out.")
    }

    func testGitConfigSanitizesCredentialedRemotes() {
        let config = """
        [remote "origin"]
            url = https://alice:s3cr3t_pat_token@github.com/acme/checklist.git?access_token=abc
        [remote "upstream"]
            url = ssh://git:pw@git.example.com:22/org/checklist.git
        [remote "scp"]
            url = git@github.com:acme/scp-repo.git
        """
        let remotes = IntegrationGitConfig.parseRemotes(from: config)
        XCTAssertEqual(remotes, [
            "origin=https://github.com/acme/checklist.git",
            "upstream=ssh://git.example.com:22/org/checklist.git",
            "scp=https://github.com/acme/scp-repo.git",
        ])
        XCTAssertFalse(remotes.joined().contains("s3cr3t"))
        XCTAssertFalse(remotes.joined().contains("alice"))
        XCTAssertFalse(remotes.joined().contains("access_token"))
        XCTAssertFalse(remotes.joined().contains("@"))
    }

    func testSettingsProjectMappingCarriesSanitizedGitRemotesOnInitAndRefresh() async throws {
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("cl756-settings-map-\(UUID().uuidString)")
        let gitDir = tmp.appendingPathComponent(".git")
        try FileManager.default.createDirectory(at: gitDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }
        try "[remote \"origin\"]\n\turl = https://alice:top_secret_pw@github.com/acme/mapped-app.git?token=leak\n".write(
            to: gitDir.appendingPathComponent("config"), atomically: true, encoding: .utf8
        )

        let storageProjects = [StorageProject(id: "p-map", name: "Mapped App", workspacePath: tmp.path)]
        // 1) Initial Settings mapping
        let initial = IntegrationsSettingsTab.mapProjects(storageProjects)
        XCTAssertEqual(initial.first?.workspacePath, tmp.path)
        XCTAssertEqual(initial.first?.resolvedGitRemotes, ["origin=https://github.com/acme/mapped-app.git"])

        // 2) Refresh mapping preserves loaded Epics AND keeps workspacePath / sanitized git_remotes
        let refreshed = IntegrationsSettingsTab.mapProjects(
            storageProjects,
            preservingEpics: ["p-map": [IntegrationEpicSummary(id: "e-1", name: "Core")]]
        )
        XCTAssertEqual(refreshed.first?.epics.map(\.name), ["Core"])
        XCTAssertEqual(refreshed.first?.resolvedGitRemotes, ["origin=https://github.com/acme/mapped-app.git"])
        XCTAssertFalse((refreshed.first?.resolvedGitRemotes.joined() ?? "").contains("top_secret_pw"))
        XCTAssertFalse((refreshed.first?.resolvedGitRemotes.joined() ?? "").contains("alice"))

        // 3) Origin-only suggestions work end-to-end through LinkProjectViewModel using the mapped projects
        let client = FakeIntegrationsClient()
        client.scopesHandler = { req in
            let hit = req.gitRemotes == ["origin=https://github.com/acme/mapped-app.git"]
            return IntegrationScopesPage(
                scopes: [.init(canonicalID: "acme/mapped-app", displayName: "acme/mapped-app")],
                suggestions: hit ? [.init(scope: "acme/mapped-app", reason: "git_remote_exact")] : []
            )
        }
        let vm = makeGitHubLinkVM(client: client, projects: refreshed, projectID: "p-map")
        await vm.loadScopes()
        XCTAssertEqual(vm.suggestions.map(\.scopeCanonicalID), ["acme/mapped-app"])
    }

    private func makeGitHubLinkVM(
        client: FakeIntegrationsClient, projects: [IntegrationProjectSummary], projectID: String
    ) -> LinkProjectViewModel {
        LinkProjectViewModel(
            client: client,
            config: LinkProjectConfig(
                providers: [IntegrationTestFixtures.githubManifest()],
                connections: [IntegrationConnection(id: "c-1", providerID: "github", accountDisplay: "bot", state: .active)],
                projects: projects, preselectedProjectID: projectID, preselectedConnectionID: "c-1"
            )
        )
    }
}

private final class LockedList<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock(); private var items: [T] = []
    func append(_ value: T) { lock.withLock { items.append(value) } }
    func snapshot() -> [T] { lock.withLock { items } }
}
