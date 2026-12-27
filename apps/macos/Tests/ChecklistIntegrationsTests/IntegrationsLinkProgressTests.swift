import Darwin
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
        client.offerOwners("acme")
        let scope = IntegrationScopeEntry(canonicalID: "acme/new", displayName: "acme/new")
        client.scopesPage = .init(scopes: [scope])
        await vm.loadOrganizations()
        vm.selectOrganization("acme")
        await vm.loadScopes()
        vm.selectStartMode(.onlyNew)
        vm.selectScope(scope)
        await vm.awaitPreviewForTest()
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

    func testProjectSwitchClearsAndDropsLateSuggestionsAndSendsGitRemotes() async {
        let remotes = IntegrationGitConfig.parseRemotes(from: """
            [remote "origin"]
                url = https://github.com/acme/project-b.git
            """)
        let gateA = AsyncGate()
        let started = AsyncGate()
        let recordedRemotes = LockedList<[String]>()
        let client = FakeIntegrationsClient()
        client.scopesHandler = { req in
            recordedRemotes.append(req.gitRemotes)
            if req.projectID == "p-a" {
                await started.open()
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
            projects: [.init(id: "p-a", name: "Project A"), .init(id: "p-b", name: "Project B")],
            projectID: "p-a",
            loadRemotes: { pid in pid == "p-b" ? remotes : [] }
        )
        client.offerOwners("acme")
        await vm.loadOrganizations()
        vm.selectOrganization("acme")
        let loadA = Task { await vm.loadScopes() }
        await started.wait()

        vm.selectProject("p-b")
        XCTAssertTrue(vm.suggestions.isEmpty)
        XCTAssertNil(vm.selectedConnectionID)
        vm.selectConnection("c-1")
        await vm.loadOrganizations()
        vm.selectOrganization("acme")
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

    func testGitConfigSanitizesCredentialedAndSCPSuffixRemotes() {
        let config = """
        [remote "origin"]
            url = https://alice:s3cr3t_pat_token@github.com/acme/checklist.git?access_token=abc#readme
        [remote "upstream"]
            url = ssh://git:pw@git.example.com:22/org/checklist.git
        [remote "scp"]
            url = git@github.com:acme/scp-repo.git?x=1#section
        [remote "scp_frag"]
            url = user:pw@git.example.com:team/frag-repo.git#main
        """
        let remotes = IntegrationGitConfig.parseRemotes(from: config)
        XCTAssertEqual(remotes, [
            "origin=https://github.com/acme/checklist.git",
            "upstream=ssh://git.example.com:22/org/checklist.git",
            "scp=https://github.com/acme/scp-repo.git",
            "scp_frag=https://git.example.com/team/frag-repo.git",
        ])
        let joined = remotes.joined()
        XCTAssertFalse(joined.contains("s3cr3t") || joined.contains("alice") || joined.contains("access_token"))
        XCTAssertFalse(joined.contains("?") || joined.contains("#") || joined.contains("@"))
    }

    func testVerifiedWorkspaceFingerprintMatchesExactInodeAndIgnoresDecoyLabelDir() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("cl756-fp-\(UUID().uuidString)")
        let decoyDir = root.appendingPathComponent("decoy-label")
        let realDir = root.appendingPathComponent("checkout-xyz")
        try FileManager.default.createDirectory(at: decoyDir.appendingPathComponent(".git"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: realDir.appendingPathComponent(".git"), withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        try "[remote \"origin\"]\n\turl = https://github.com/decoy/wrong-repo.git\n".write(
            to: decoyDir.appendingPathComponent(".git/config"), atomically: true, encoding: .utf8
        )
        try "[remote \"origin\"]\n\turl = git@github.com:real-org/real-repo.git?x=1#section\n".write(
            to: realDir.appendingPathComponent(".git/config"), atomically: true, encoding: .utf8
        )

        var st = stat()
        XCTAssertEqual(stat(realDir.path, &st), 0)
        let rootRef = "11111111-2222-3333-4444-555555555555"
        let fp = IntegrationGitConfig.workspaceFingerprint(
            rootRef: rootRef, device: UInt64(bitPattern: Int64(st.st_dev)), inode: UInt64(st.st_ino)
        )
        let matched = IntegrationGitConfig.readVerifiedWorkspaceRemotes(rootRef: rootRef, rootFingerprint: fp, searchRoots: [root])
        XCTAssertEqual(matched, ["origin=https://github.com/real-org/real-repo.git"])

        let wrongFP = String(repeating: "0", count: 64)
        XCTAssertTrue(IntegrationGitConfig.readVerifiedWorkspaceRemotes(rootRef: rootRef, rootFingerprint: wrongFP, searchRoots: [root]).isEmpty)
    }

    private func makeGitHubLinkVM(
        client: FakeIntegrationsClient, projects: [IntegrationProjectSummary], projectID: String,
        loadRemotes: (@Sendable (String) async -> [String])? = nil
    ) -> LinkProjectViewModel {
        var config = LinkProjectConfig(
            providers: [IntegrationTestFixtures.githubManifest()],
            connections: [IntegrationConnection(id: "c-1", providerID: "github", accountDisplay: "bot", state: .active)],
            projects: projects, preselectedProjectID: projectID, preselectedConnectionID: "c-1"
        )
        config.loadProjectGitRemotes = loadRemotes
        return LinkProjectViewModel(client: client, config: config)
    }
}

private final class LockedList<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock(); private var items: [T] = []
    func append(_ value: T) { lock.withLock { items.append(value) } }
    func snapshot() -> [T] { lock.withLock { items } }
}
