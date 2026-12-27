import Foundation

/// Pure scope/suggestion annotation and persistence helpers for `LinkProjectViewModel`.
@MainActor
extension LinkProjectViewModel {
    func matchedScope(for suggestion: IntegrationSuggestion) -> IntegrationScopeEntry? {
        let lower = suggestion.scopeCanonicalID.lowercased()
        return scopes.first { $0.canonicalID.lowercased() == lower }
    }

    func matchesHost(_ scope: IntegrationScopeEntry) -> Bool {
        guard selectedProvider?.host.mode == .configurable else { return true }
        return hostsMatch(existing: scope.host, target: normalizedHost(selectedConnection?.host))
    }

    func linkedProject(for canonicalID: String, host: String?, providerID: String?) -> (id: String, name: String)? {
        guard let providerID else { return nil }
        let lower = canonicalID.lowercased(), targetHost = normalizedHost(host ?? selectedConnection?.host)
        guard let existing = existingLinks.first(where: {
            $0.providerID == providerID && $0.externalScope.lowercased() == lower && hostsMatch(existing: $0.host, target: targetHost)
        }) else { return nil }
        return (existing.projectID, projects.first(where: { $0.id == existing.projectID })?.name ?? "another project")
    }

    func annotateSuggestions(_ raw: [IntegrationSuggestion], scopes: [IntegrationScopeEntry], providerID: String?) -> [IntegrationSuggestion] {
        let scopeByID = Dictionary(scopes.map { ($0.canonicalID.lowercased(), $0) }, uniquingKeysWith: { first, _ in first })
        return raw.map { item in
            var copy = item
            let matched = scopeByID[item.scopeCanonicalID.lowercased()]
            if copy.visibility == .unknown, let vis = matched?.visibility, vis != .unknown { copy.visibility = vis }
            if !copy.isAlreadyLinked { copy.linkedProjectID = matched?.linkedProjectID; copy.linkedProjectName = matched?.linkedProjectName }
            let host = matched?.host.isEmpty == false ? matched?.host : selectedConnection?.host
            if !copy.isAlreadyLinked, let linked = linkedProject(for: item.scopeCanonicalID, host: host, providerID: item.providerID ?? providerID) {
                copy.linkedProjectID = linked.id; copy.linkedProjectName = linked.name
            }
            return copy
        }
    }

    func annotateLinkedScopes(_ entries: [IntegrationScopeEntry], providerID: String?) -> [IntegrationScopeEntry] {
        entries.map { entry in
            guard !entry.isAlreadyLinked else { return entry }
            let host = entry.host.isEmpty ? selectedConnection?.host : entry.host
            guard let linked = linkedProject(for: entry.canonicalID, host: host, providerID: providerID) else { return entry }
            var copy = entry; copy.linkedProjectID = linked.id; copy.linkedProjectName = linked.name; return copy
        }
    }

    func performSave(connectionID: String, projectID: String, scope: IntegrationScopeEntry) async throws -> IntegrationLink {
        if let editingLink {
            var req = EditLinkRequest(linkID: editingLink.id, projectID: editingLink.projectID, expectedRevision: editingLink.revision)
            req.epicMode = epicMode; req.epicID = epicMode == .existing ? selectedEpicID : nil
            req.startMode = editingLink.startModeLocked ? nil : startMode; req.writeBack = writeBack; req.activityNotesEnabled = activityNotesEnabled
            return try await client.editLink(req)
        }
        var req = CreateLinkRequest(connectionID: connectionID, projectID: projectID, externalScope: scope.canonicalID)
        req.scopeDisplay = scope.displayName; req.visibility = scope.visibility
        req.epicMode = epicMode; req.epicID = epicMode == .existing ? selectedEpicID : nil
        req.startMode = startMode; req.writeBack = writeBack; req.activityNotesEnabled = activityNotesEnabled
        let saved = try await client.createLink(req)
        if checkNowAfterSaving, let started = try? await client.startCheck(StartCheckRequest(scope: .project, projectID: projectID)) {
            startedCheckRun = (projectID: projectID, runID: started.runID)
        }
        return saved
    }

    private func hostsMatch(existing: String, target: String) -> Bool {
        let lhs = normalizedHost(existing)
        if lhs.isEmpty || target.isEmpty { return true }
        return lhs == target
    }

    private func normalizedHost(_ raw: String?) -> String {
        guard let raw else { return "" }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let noScheme = trimmed.hasPrefix("https://") ? String(trimmed.dropFirst(8)) : trimmed
        return noScheme.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
    }
}
