import ChecklistOwner
import ChecklistTransport
import Foundation

extension WatchModel {
    func run(projects: Bool = false) {
        selection = UUID()
        action?.cancel()
        let includeProjects = projects || self.projects.isLoading
        guard includeProjects else { return }
        action = Task { [weak self] in
            do { try await self?.load(projects: true, generation: nil) }
            catch { return }
        }
    }

    func load(projects readProjects: Bool, generation: ReconciliationGeneration?) async throws {
        try await WatchWindowReads.$windowID.withValue(windowID) {
            try await loadWindow(projects: readProjects, generation: generation)
        }
    }

    private func loadWindow(projects readProjects: Bool, generation: ReconciliationGeneration?) async throws {
        guard readProjects, let client, canLoadWindow(generation: generation) else { return }
        let stamp = selection
        let denied = deniedProjects
        let newProjects = await capture { try await fetchProjects(client, denied: denied) }
        try Task.checkCancellation()
        guard stamp == selection, self.client === client, denied == deniedProjects else { return }

        func publish() {
            if !newProjects.isStale || projects.value == nil { projects = newProjects }
        }
        if let generation {
            try generation.publish(publish)
            // Keep the transport cursor at the last reconciled snapshot after a connection loss.
            if newProjects.isStale { throw ClientError.offline }
        } else {
            publish()
        }
    }

    private func canLoadWindow(generation: ReconciliationGeneration?) -> Bool {
        // Reconnect after a 401 SSE refusal reconciles while status is still .authenticationRequired.
        status != .revoked && (generation != nil || status != .authenticationRequired)
    }

    func prepareReconciliation(_ client: ChecklistClient, bootstrap: Bool,
                               revoked: Set<OpaqueID>, grantChanged: Bool) {
        if self.client !== client { detachLocal(); self.client = client; deniedProjects = [] }
        if bootstrap {
            deniedProjects = []
            if projects.value == nil { clearPages() }
        }
        if !revoked.isEmpty {
            deniedProjects.formUnion(revoked)
            concealRevoked()
        }
        if grantChanged {
            selection = UUID()
            action?.cancel()
        }
        available = true
    }

    func clearPages() {
        selection = UUID()
        action?.cancel()
        projects = .loading
    }

    private func concealRevoked() {
        selection = UUID()
        action?.cancel()
        if let rows = projects.value {
            projects = .loaded(rows.filter { !deniedProjects.contains($0.id.project.opaqueID) })
        }
        if navigation.entries.contains(where: { deniedProjects.contains($0.destination.id.project.opaqueID) }) {
            navigation.close(restoreFocus: false)
        }
        if let selectedProject, deniedProjects.contains(selectedProject.project.opaqueID) {
            self.selectedProject = nil
            tab = .tickets
            query = WatchQuery()
            epicSearch = ""
            includesArchivedEpics = false
        }
    }
}

private func capture<T: Sendable>(_ load: @Sendable () async throws -> T) async -> WatchLoad<T> {
    do { return .loaded(try await load()) }
    catch { return .failed(WatchIssue(error)) }
}
