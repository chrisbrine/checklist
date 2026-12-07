import ChecklistOwner
import ChecklistTransport
import Foundation

@MainActor
package final class WatchWorkspacePeers {
    private weak var primary: WatchModel?
    private var windows: [WatchWorkspacePeer] = []
    package var prepareAuxiliary: ((Bool, [ResourceInvalidation], ReconciliationGeneration) throws -> Void)?
    package var reconcileAuxiliary: ((WorkspaceBootstrap?, [ResourceInvalidation],
                                      ReconciliationGeneration, ChecklistClient) async throws -> Void)?

    package init(primary: WatchModel) {
        self.primary = primary
        primary.workspacePeers = self
    }

    package func register(_ watcher: WatchModel) {
        guard !windows.contains(where: { $0.watcher === watcher }), let primary else { return }
        windows.removeAll { $0.watcher == nil }
        windows.append(.init(watcher))
        watcher.joinWorkspace(from: primary)
    }

    package func unregister(_ watcher: WatchModel) {
        windows.removeAll { $0.watcher == nil || $0.watcher === watcher }
        watcher.detach()
    }

    var liveWatchers: [WatchModel] { windows.compactMap(\.watcher) }
}

@MainActor
private final class WatchWorkspacePeer {
    weak var watcher: WatchModel?

    init(_ watcher: WatchModel) { self.watcher = watcher }
}

struct WatchInvalidations {
    let bootstrap: Bool
    let global: Bool
    let revoked: Set<OpaqueID>
    let affected: Set<OpaqueID>
    let grantChanged: Bool
    let refreshProjects: Bool
    let changed: Bool
    let storageChanged: Bool

    init(_ bootstrap: WorkspaceBootstrap?, _ changes: [ResourceInvalidation]) {
        self.bootstrap = bootstrap != nil
        global = bootstrap != nil || changes.contains { $0.projectID == nil && !Self.storageOnlyEvents.contains($0.kind) }
        revoked = Set(changes.filter { ["grant_revoked", "scope_revoked"].contains($0.kind) }
            .compactMap { $0.projectID.opaqueID })
        affected = Set(changes.compactMap { $0.projectID.opaqueID })
        grantChanged = changes.contains { $0.entityKind == "grant" }
        refreshProjects = global || !revoked.isEmpty || changes.contains {
            ["project", "grant"].contains($0.entityKind ?? "")
        }
        changed = bootstrap != nil || changes.contains { !Self.storageOnlyEvents.contains($0.kind) }
        storageChanged = bootstrap != nil || grantChanged || !revoked.isEmpty || changes.contains {
            $0.kind == "reconnect" || Self.storageOnlyEvents.contains($0.kind)
        }
    }

    private static let storageOnlyEvents: Set<String> = [
        "backup_attention_changed", "backup_attention_dismissed", "backup_created", "backup_pruned",
        "backup_retention_deferred", "restore_copy_created"
    ]

    var scopeChanged: Bool { bootstrap || grantChanged || !revoked.isEmpty }

    func reloadListing(project: WatchID?) -> Bool {
        global || !revoked.isEmpty || (project.map { affected.contains($0.project.opaqueID) } ?? !affected.isEmpty)
    }
}

@MainActor
struct WatchReconciliation {
    let watcher: WatchModel
    let listing: Bool
    let refresh: UUID?
}
