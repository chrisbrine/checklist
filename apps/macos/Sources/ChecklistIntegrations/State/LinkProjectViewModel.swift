import Foundation
import Observation

public enum LinkPreviewState: Equatable, Sendable {
    case idle, loading, loaded(IntegrationLinkPreview), failed(String)
}

public struct LinkProjectConfig: Sendable {
    public var providers: [IntegrationProviderManifest], connections: [IntegrationConnection]
    public var projects: [IntegrationProjectSummary], existingLinks: [IntegrationLink] = []
    public var preselectedProjectID: String?, preselectedConnectionID: String?
    public var loadProjectEpics: (@Sendable (String) async -> [IntegrationEpicSummary])?
    public var loadProjectGitRemotes: (@Sendable (String) async -> [String])?
    public var announce: @MainActor (String) -> Void = { IntegrationVoiceOver.announce($0) }

    public init(
        providers: [IntegrationProviderManifest], connections: [IntegrationConnection],
        projects: [IntegrationProjectSummary], preselectedProjectID: String? = nil, preselectedConnectionID: String? = nil
    ) {
        self.providers = providers; self.connections = connections; self.projects = projects
        self.preselectedProjectID = preselectedProjectID; self.preselectedConnectionID = preselectedConnectionID
    }
}

/// `@MainActor` observable view model for `LinkProjectSheet` (create & edit modes, §2.5, §D #21-#24).
@MainActor
@Observable
public final class LinkProjectViewModel {
    public static let maxSuggestions = 5
    public let providers: [IntegrationProviderManifest], connections: [IntegrationConnection]
    public let projects: [IntegrationProjectSummary], existingLinks: [IntegrationLink]
    public private(set) var editingLink: IntegrationLink?

    public var selectedConnectionID: String?; public var selectedProjectID: String?; public var selectedScope: IntegrationScopeEntry?
    public var scopeSearchQuery = ""; public var epicMode: EpicMode = .createOnFirstItem; public var selectedEpicID: String?
    public var startMode: StartMode = .allOpen; public var writeBack = LinkWriteBackConfig()
    public var activityNotesEnabled = true; public var checkNowAfterSaving = true

    public private(set) var scopes: [IntegrationScopeEntry] = []; public private(set) var suggestions: [IntegrationSuggestion] = []
    public private(set) var nextScopeCursor: String?; public private(set) var loadingScopes = false; public private(set) var scopesError: String?
    public private(set) var previewState: LinkPreviewState = .idle; public private(set) var saving = false
    public private(set) var saveError: String?; public private(set) var uncertainSaveCommandID: String?
    public internal(set) var startedCheckRun: (projectID: String, runID: String)?
    private var loadedEpicsByProject: [String: [IntegrationEpicSummary]] = [:]
    private var loadedRemotesByProject: [String: [String]] = [:]

    @ObservationIgnored let client: any IntegrationsClientProtocol; @ObservationIgnored private let announce: @MainActor (String) -> Void
    @ObservationIgnored private let loadProjectEpics: (@Sendable (String) async -> [IntegrationEpicSummary])?
    @ObservationIgnored private let loadProjectGitRemotes: (@Sendable (String) async -> [String])?
    @ObservationIgnored private var previewTask: Task<Void, Never>?; @ObservationIgnored private var previewToken: UInt64 = 0
    @ObservationIgnored private var scopesTask: Task<Void, Never>?; @ObservationIgnored private var scopesToken: UInt64 = 0
    @ObservationIgnored private var epicLoadTask: Task<Void, Never>?

    public init(client: any IntegrationsClientProtocol, config: LinkProjectConfig, editing: IntegrationLink? = nil) {
        self.client = client; self.providers = config.providers; self.connections = config.connections
        self.projects = config.projects; self.existingLinks = config.existingLinks
        self.editingLink = editing; self.loadProjectEpics = config.loadProjectEpics
        self.loadProjectGitRemotes = config.loadProjectGitRemotes; self.announce = config.announce
        if let editing { configureEditing(editing) } else {
            selectedConnectionID = config.preselectedConnectionID ?? config.connections.first?.id
            selectedProjectID = config.preselectedProjectID
            applyProviderActionDefaults()
        }
    }

    public var isEditing: Bool { editingLink != nil }
    public var isStartModeLocked: Bool { editingLink?.startModeLocked == true }
    public var showsAccountPicker: Bool { !isEditing && connections.count > 1 }
    public var selectedConnection: IntegrationConnection? { connections.first { $0.id == selectedConnectionID } }
    public var selectedProject: IntegrationProjectSummary? { projects.first { $0.id == selectedProjectID } }
    public var availableEpics: [IntegrationEpicSummary] {
        if let projectID = selectedProjectID, let loaded = loadedEpicsByProject[projectID] { return loaded }
        return selectedProject?.epics ?? []
    }
    public var visibleSuggestions: [IntegrationSuggestion] { isEditing ? [] : Array(suggestions.prefix(Self.maxSuggestions)) }
    public var selectedScopeVisibility: ExternalVisibility { editingLink?.visibility ?? selectedScope?.visibility ?? .private }
    public var selectedProvider: IntegrationProviderManifest? {
        guard let id = editingLink?.providerID ?? selectedConnection?.providerID else { return nil }
        return providers.first { $0.id == id }
    }

    public var saveBlockedReason: String? {
        if saving { return "Saving link…" }
        if selectedConnectionID == nil { return "Choose an account first." }
        if selectedProjectID == nil { return "Choose a project first." }
        if selectedScope == nil { return "Choose a \(selectedProvider?.scopeNoun.singular ?? "source") first." }
        if epicMode == .existing, selectedEpicID == nil { return "Choose an Epic." }
        return previewBlockedReason
    }

    public func loadScopes(append: Bool = false) async {
        if let task = beginLoadScopes(append: append) { await task.value }
    }

    private func beginLoadScopes(append: Bool) -> Task<Void, Never>? {
        guard !isEditing, let connectionID = selectedConnectionID else { return nil }
        scopesTask?.cancel(); scopesToken &+= 1; let token = scopesToken
        var req = ScopesListRequest(
            connectionID: connectionID, projectID: selectedProjectID,
            query: scopeSearchQuery.isEmpty ? nil : scopeSearchQuery, cursor: append ? nextScopeCursor : nil, limit: 25
        )
        req.gitRemotes = selectedProject?.gitRemotes ?? []
        loadingScopes = true; scopesError = nil
        let task = Task<Void, Never> { [weak self] in await self?.runLoadScopes(req, append: append, token: token) }
        scopesTask = task; return task
    }

    public func selectConnection(_ connectionID: String) {
        guard !isEditing, connectionID != selectedConnectionID else { return }
        scopesTask?.cancel(); scopesToken &+= 1
        selectedConnectionID = connectionID; selectedScope = nil; scopes = []; suggestions = []; nextScopeCursor = nil
        cancelPreview(); applyProviderActionDefaults()
    }

    public func selectProject(_ projectID: String?) {
        guard !isEditing, projectID != selectedProjectID else { return }
        scopesTask?.cancel(); scopesToken &+= 1; suggestions = []
        selectedProjectID = projectID
        if epicMode == .existing, !availableEpics.contains(where: { $0.id == selectedEpicID }) { selectedEpicID = availableEpics.first?.id }
        loadEpicsForSelectedProject()
        if selectedConnectionID != nil { _ = beginLoadScopes(append: false) }
        if selectedScope != nil { requestPreview() }
    }

    public func loadEpicsForSelectedProject() {
        guard let projectID = selectedProjectID, let loader = loadProjectEpics,
              loadedEpicsByProject[projectID] == nil, selectedProject?.epics.isEmpty != false else { return }
        epicLoadTask?.cancel()
        epicLoadTask = Task { [weak self] in
            let loaded = await loader(projectID)
            guard !Task.isCancelled, let self else { return }
            self.loadedEpicsByProject[projectID] = loaded
            if self.selectedProjectID == projectID, self.epicMode == .existing,
               !loaded.contains(where: { $0.id == self.selectedEpicID }) {
                self.selectedEpicID = loaded.first?.id
            }
        }
    }

    public func applySuggestion(_ suggestion: IntegrationSuggestion) {
        guard !isEditing else { return }
        let matched = matchedScope(for: suggestion)
        let providerID = suggestion.providerID ?? selectedConnection?.providerID
        let targetHost = matched?.host.isEmpty == false ? matched?.host : selectedConnection?.host
        guard !suggestion.isAlreadyLinked, matched?.isAlreadyLinked != true,
              linkedProject(for: suggestion.scopeCanonicalID, host: targetHost, providerID: providerID) == nil else { return }
        let switched = suggestion.connectionID != nil && suggestion.connectionID != selectedConnectionID
        if let connID = suggestion.connectionID { selectedConnectionID = connID }
        if let projID = suggestion.projectID { selectedProjectID = projID; loadEpicsForSelectedProject() }
        let resolvedVisibility = (matched?.visibility).flatMap { $0 == .unknown ? nil : $0 } ?? suggestion.visibility
        var entry = IntegrationScopeEntry(
            canonicalID: matched?.canonicalID ?? suggestion.scopeCanonicalID,
            displayName: matched?.displayName ?? suggestion.scopeDisplay, visibility: resolvedVisibility
        )
        entry.host = targetHost ?? ""; selectedScope = entry
        applyProviderActionDefaults()
        if switched { scopes = []; suggestions = []; nextScopeCursor = nil; _ = beginLoadScopes(append: false) }
        requestPreview()
    }

    public func selectScope(_ scope: IntegrationScopeEntry) {
        guard !isEditing, !scope.isAlreadyLinked else { return }
        selectedScope = scope; requestPreview()
    }

    public func selectStartMode(_ mode: StartMode) {
        guard !isStartModeLocked else { return }
        startMode = mode; if !isEditing { requestPreview() }
    }

    public func requestPreview() {
        cancelPreview()
        guard !isEditing, let connectionID = selectedConnectionID, let projectID = selectedProjectID, let scope = selectedScope else {
            previewState = .idle; return
        }
        previewToken &+= 1; let token = previewToken; previewState = .loading
        let req = LinkPreviewRequest(projectID: projectID, connectionID: connectionID, externalScope: scope.canonicalID)
        previewTask = Task { [weak self] in await self?.runPreview(req, token: token) }
    }

    public func cancelPreview() { previewTask?.cancel(); previewTask = nil; previewToken &+= 1; previewState = .idle }
    public func cancelPendingWork() { cancelPreview(); scopesTask?.cancel(); scopesTask = nil; scopesToken &+= 1; epicLoadTask?.cancel(); epicLoadTask = nil }

    public func save() async -> IntegrationLink? {
        guard saveBlockedReason == nil, let connectionID = selectedConnectionID,
              let projectID = selectedProjectID, let scope = selectedScope else { return nil }
        saving = true; saveError = nil; uncertainSaveCommandID = nil; startedCheckRun = nil; defer { saving = false }
        do {
            return try await performSave(connectionID: connectionID, projectID: projectID, scope: scope)
        } catch let error as IntegrationsClientError where error.isRevisionConflict {
            await reloadEditedLinkAfterConflict()
            return reportSaveError("This link changed while you were editing. Review it and save again.")
        } catch let error as IntegrationsClientError {
            if let cmdID = error.uncertainCommandID {
                uncertainSaveCommandID = cmdID
                return reportSaveError("Checklist is not sure this link was saved.")
            }
            return reportSaveError(IntegrationCopy.clientErrorMessage(error))
        } catch {
            return reportSaveError(IntegrationCopy.clientErrorMessage(error))
        }
    }

    public func checkSaveReceipt() async -> Bool {
        guard let cmdID = uncertainSaveCommandID else { return false }
        do {
            let outcome = try await client.recoverCommandReceipt(commandID: cmdID)
            switch outcome {
            case .committed: uncertainSaveCommandID = nil; saveError = nil; return true
            case .pending: saveError = "Still waiting for the server reply."; return false
            case .absent: uncertainSaveCommandID = nil; saveError = "The server did not receive the save. Save again."; return false
            case .rejected: uncertainSaveCommandID = nil; saveError = "The server refused that change. Review and save again."; return false
            }
        } catch { saveError = IntegrationCopy.clientErrorMessage(error); return false }
    }

    private func reportSaveError(_ message: String) -> IntegrationLink? {
        saveError = message; announce(message); return nil
    }

    private var previewBlockedReason: String? {
        guard !isEditing, startMode == .allOpen else { return nil }
        let plural = selectedProvider?.itemNoun.plural ?? "items"
        switch previewState {
        case .loaded: return nil
        case .loading, .idle: return "Waiting for the open \(plural) count…"
        case .failed: return "Count open \(plural) before saving."
        }
    }

    private func configureEditing(_ editing: IntegrationLink) {
        selectedConnectionID = editing.connectionID; selectedProjectID = editing.projectID
        var entry = IntegrationScopeEntry(canonicalID: editing.externalScope, displayName: editing.scopeDisplay, visibility: editing.visibility)
        entry.host = editing.host; selectedScope = entry
        epicMode = editing.epicMode; selectedEpicID = editing.epicID; startMode = editing.startMode
        writeBack = editing.writeBack; activityNotesEnabled = editing.activityNotesEnabled; checkNowAfterSaving = false
    }

    private func runLoadScopes(_ request: ScopesListRequest, append: Bool, token: UInt64) async {
        defer { if scopesToken == token { loadingScopes = false } }
        do {
            guard let resolved = await resolveRemotes(for: request, token: token) else { return }
            let page = try await client.fetchScopes(resolved)
            guard !Task.isCancelled, scopesToken == token else { return }
            let providerID = page.providerID ?? selectedConnection?.providerID
            let annotated = annotateLinkedScopes(page.scopes, providerID: providerID)
            if append { scopes.append(contentsOf: annotated) } else {
                scopes = annotated
                suggestions = annotateSuggestions(page.suggestions, scopes: annotated, providerID: providerID)
            }
            nextScopeCursor = page.nextCursor
        } catch { guard !Task.isCancelled, scopesToken == token else { return }; scopesError = IntegrationCopy.clientErrorMessage(error) }
    }

    private func resolveRemotes(for request: ScopesListRequest, token: UInt64) async -> ScopesListRequest? {
        var resolved = request
        guard resolved.gitRemotes.isEmpty, let pid = resolved.projectID, let loader = loadProjectGitRemotes else { return resolved }
        if let cached = loadedRemotesByProject[pid] { resolved.gitRemotes = cached; return resolved }
        let loaded = await loader(pid)
        guard !Task.isCancelled, scopesToken == token else { return nil }
        loadedRemotesByProject[pid] = loaded; resolved.gitRemotes = loaded
        return resolved
    }

    private func runPreview(_ request: LinkPreviewRequest, token: UInt64) async {
        do {
            let preview = try await client.previewLink(request)
            guard !Task.isCancelled, previewToken == token else { return }
            previewState = .loaded(preview)
        } catch {
            guard !Task.isCancelled, previewToken == token else { return }
            previewState = .failed("Could not count the \(selectedProvider?.itemNoun.plural ?? "issues").")
        }
    }

    private func reloadEditedLinkAfterConflict() async {
        guard let currentID = editingLink?.id, let overview = try? await client.fetchOverview(),
              let fresh = overview.links.first(where: { $0.id == currentID }) else { return }
        editingLink = fresh; configureEditing(fresh)
    }

    private func applyProviderActionDefaults() {
        guard let provider = selectedProvider else { return }
        var config = LinkWriteBackConfig()
        for action in provider.supportedActions { config.setEnabled(action.defaultEnabled, actionID: action.id) }
        writeBack = config
    }
}
