import ChecklistTransport
import SwiftUI

struct WorkspaceProjectIcons: ViewModifier {
    let watcher: WatchModel
    let cache: ProjectIconCache
    @State private var authorization: Authorization?

    private struct Request: Equatable {
        let client: ObjectIdentifier
        let projects: [OpaqueID: ProjectIconAccess]
    }

    private struct Authorization {
        let request: Request
        let readers: [OpaqueID: ProjectIconReader]
    }

    private var request: Request? {
        guard watcher.status == .current, let client = watcher.client else { return nil }
        var projects: [OpaqueID: ProjectIconAccess] = [:]
        for project in watcher.projects.value ?? [] {
            guard let generation = project.value["grant_generation"].display else { continue }
            projects[project.id.project.opaqueID] = .init(project: project.id.project, generation: generation,
                                                        scopeRevision: watcher.iconScopeRevision)
        }
        return Request(client: ObjectIdentifier(client), projects: projects)
    }

    func body(content: Content) -> some View {
        let request = self.request
        content
            .environment(\.projectIconReaders, authorization?.request == request ? authorization?.readers ?? [:] : [:])
            .task(id: request) { await load(request) }
    }

    private func load(_ request: Request?) async {
        guard let request, let client = watcher.client, request.client == ObjectIdentifier(client),
              let scope = try? await client.currentScope(), !Task.isCancelled, self.request == request else { return }
        let readers = request.projects.mapValues {
            ProjectIconReader(client: client, scope: scope, access: $0, cache: cache)
        }
        authorization = Authorization(request: request, readers: readers)
    }
}
