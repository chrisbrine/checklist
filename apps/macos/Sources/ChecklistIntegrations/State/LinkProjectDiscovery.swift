import Foundation

@MainActor
extension LinkProjectViewModel {
    package var canChangeSource: Bool { !isEditing && !saving && uncertainSaveCommandID == nil }

    func clearOrganizations() {
        organizationsToken &+= 1
        organizations = []
        nextOrganizationCursor = nil
        organizationsError = nil
        loadingOrganizations = false
        selectedOrganizationID = nil
        scopeSearchQuery = ""
        clearScopes()
    }

    func clearScopes() {
        scopesToken &+= 1
        loadingScopes = false
        scopes = []
        suggestions = []
        nextScopeCursor = nil
        scopesError = nil
        selectedScope = nil
        if uncertainSaveCommandID == nil { saveError = nil }
        cancelPreview()
    }

    public func selectOrganization(_ id: String?) {
        guard canChangeSource, id != selectedOrganizationID else { return }
        selectedOrganizationID = organizations.first { $0.id == id }?.id
        scopeSearchQuery = ""
        clearScopes()
    }

    private func listRequest(append: Bool, cursor: String?) -> ScopesListRequest? {
        guard canChangeSource, let connection = selectedConnection, let project = selectedProject,
              !append || cursor != nil else { return nil }
        return .init(connectionID: connection.id, projectID: project.id, cursor: append ? cursor : nil)
    }

    public func loadOrganizations(append: Bool = false) async {
        guard let request = listRequest(append: append, cursor: nextOrganizationCursor) else { return }
        if !append { clearOrganizations() }
        organizationsToken &+= 1
        let token = organizationsToken
        loadingOrganizations = true
        organizationsError = nil
        defer { if organizationsToken == token { loadingOrganizations = false } }
        do {
            let page = try await client.fetchOrganizations(request)
            guard !Task.isCancelled, organizationsToken == token else { return }
            try accept(page, for: request)
        } catch {
            guard !Task.isCancelled, organizationsToken == token else { return }
            discoveryFailed(error, listingOrganizations: true)
        }
    }

    private func accept(_ page: IntegrationOrganizationsPage, for request: ScopesListRequest) throws {
        guard page.connectionID == request.connectionID, page.providerID == selectedConnection?.providerID else {
            throw IntegrationsClientError.invalidResponse
        }
        var seen = Set(organizations.map(\.id))
        organizations += page.organizations.filter { validPart($0.id) && seen.insert($0.id).inserted }
        nextOrganizationCursor = page.hasMore ? nextPage(page.nextCursor, after: request.cursor) : nil
    }

    public func loadScopes(append: Bool = false) async {
        guard let owner = selectedOrganizationID, var request = listRequest(append: append, cursor: nextScopeCursor) else { return }
        if !append { clearScopes() }
        scopesToken &+= 1
        let token = scopesToken
        request.query = scopeSearchQuery.isEmpty ? nil : scopeSearchQuery
        request.organization = owner
        loadingScopes = true
        scopesError = nil
        defer { if scopesToken == token { loadingScopes = false } }
        do {
            request.gitRemotes = await remotes(token: token)
            guard scopesCurrent(token) else { return }
            let page = try await client.fetchScopes(request)
            guard scopesCurrent(token) else { return }
            try accept(page, owner: owner)
            nextScopeCursor = nextPage(page.nextCursor, after: request.cursor)
        } catch {
            guard scopesCurrent(token) else { return }
            discoveryFailed(error, listingOrganizations: false)
        }
    }

    private func discoveryFailed(_ error: Error, listingOrganizations: Bool) {
        let refusal = error as? IntegrationsClientError
        if refusal?.refusalCode == "INTEGRATION_CREDENTIAL_VALIDATION_FAILED" {
            clearOrganizations()
            organizationsError = "This account could not access the service. Check its permissions in Settings → Integrations."
        } else if listingOrganizations {
            if refusal?.isAccessRefused == true { clearOrganizations() }
            organizationsError = IntegrationCopy.clientErrorMessage(error)
        } else {
            if refusal?.isAccessRefused == true { clearScopes() }
            scopesError = IntegrationCopy.clientErrorMessage(error)
        }
    }

    private func scopesCurrent(_ token: UInt64) -> Bool { !Task.isCancelled && scopesToken == token }

    private func remotes(token: UInt64) async -> [String] {
        guard let project = selectedProject else { return [] }
        guard project.gitRemotes.isEmpty, let loadProjectGitRemotes else { return project.gitRemotes }
        if let cached = loadedRemotesByProject[project.id] { return cached }
        let loaded = await loadProjectGitRemotes(project.id)
        if !Task.isCancelled, scopesToken == token { loadedRemotesByProject[project.id] = loaded }
        return loaded
    }

    private func accept(_ page: IntegrationScopesPage, owner: String) throws {
        guard let connection = selectedConnection,
              page.connectionID == nil || page.connectionID == connection.id,
              page.providerID == nil || page.providerID == connection.providerID else {
            throw IntegrationsClientError.invalidResponse
        }
        var known = Set(scopes.map { $0.canonicalID.lowercased() })
        let matching = page.scopes.filter { belongs($0, to: owner) && known.insert($0.canonicalID.lowercased()).inserted }
        scopes += annotateLinkedScopes(matching, providerID: connection.providerID)
        var suggested = Set(suggestions.map(\.id))
        let current = page.suggestions.filter { matchesContext($0) && suggested.insert($0.id).inserted }
        suggestions += annotateSuggestions(current, scopes: scopes, providerID: connection.providerID)
    }

    private func belongs(_ scope: IntegrationScopeEntry, to owner: String) -> Bool {
        let parts = scope.canonicalID.components(separatedBy: "/")
        return parts.count == 2 && parts[0].lowercased() == owner.lowercased() && validPart(parts[1]) && matchesHost(scope)
    }

    private func matchesContext(_ item: IntegrationSuggestion) -> Bool {
        if let id = item.projectID, id != selectedProjectID { return false }
        if let id = item.connectionID, id != selectedConnectionID { return false }
        if let id = item.providerID, id != selectedConnection?.providerID { return false }
        return matchedScope(for: item) != nil
    }

    private func nextPage(_ cursor: String?, after previous: String?) -> String? {
        guard let cursor, !cursor.isEmpty, cursor != previous else { return nil }
        return cursor
    }

    private func validPart(_ value: String) -> Bool {
        !value.isEmpty && value != "." && value != ".." && !value.contains("/") && !value.contains(where: \.isWhitespace)
    }
}
