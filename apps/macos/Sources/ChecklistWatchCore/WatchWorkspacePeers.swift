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
    let grantChanged: Bool
    let refreshProjects: Bool
    let changed: Bool
    let admissionChanged: Bool
    let storageChanged: Bool
    let integrationChanged: Bool
    private let rawChanges: [ResourceInvalidation]

    init(_ bootstrap: WorkspaceBootstrap?, _ changes: [ResourceInvalidation]) {
        self.bootstrap = bootstrap != nil
        rawChanges = changes
        global = bootstrap != nil || changes.contains { $0.projectID == nil && !Self.isNonGlobalEvent($0) }
        revoked = Set(changes.filter { ["grant_revoked", "scope_revoked"].contains($0.kind) }
            .compactMap { $0.projectID.opaqueID })
        grantChanged = changes.contains { $0.entityKind == "grant" }
        refreshProjects = global || !revoked.isEmpty || changes.contains {
            ["project", "grant"].contains($0.entityKind ?? "")
        }
        changed = bootstrap != nil || changes.contains { !Self.isNonGlobalEvent($0) }
        admissionChanged = bootstrap != nil || grantChanged || !revoked.isEmpty ||
            changes.contains(where: ProjectionInvalidationRules.changesAdmission)
        storageChanged = Self.hasStorageChange(changes, bootstrap: bootstrap != nil, grantChanged: grantChanged, revoked: !revoked.isEmpty)
        integrationChanged = Self.hasIntegrationChange(changes, bootstrap: bootstrap != nil, grantChanged: grantChanged, revoked: !revoked.isEmpty)
    }

    private static func isNonGlobalEvent(_ change: ResourceInvalidation) -> Bool {
        storageOnlyEvents.contains(change.kind) || (change.projectID == nil && change.entityKind == "integration")
    }

    private static func hasStorageChange(_ changes: [ResourceInvalidation], bootstrap: Bool, grantChanged: Bool, revoked: Bool) -> Bool {
        bootstrap || grantChanged || revoked || changes.contains { $0.kind == "reconnect" || storageOnlyEvents.contains($0.kind) }
    }

    private static func hasIntegrationChange(_ changes: [ResourceInvalidation], bootstrap: Bool, grantChanged: Bool, revoked: Bool) -> Bool {
        bootstrap || grantChanged || revoked || changes.contains { $0.kind == "reconnect" || $0.entityKind == "integration" }
    }

    private static let storageOnlyEvents: Set<String> = [
        "backup_attention_changed", "backup_attention_dismissed", "backup_created", "backup_pruned",
        "backup_retention_deferred", "restore_copy_created"
    ]

    var scopeChanged: Bool { bootstrap || grantChanged || !revoked.isEmpty }

    /// The same rule ends a running media read in the transport, so a change does both or neither.
    /// Known gap: a canceled ticket cancels its human request with only a task event. Such a request can hide a take
    /// only when it names a media item. No command creates one, but an import can.
    func affectsMedia(of project: WatchID?) -> Bool {
        scopeChanged || rawChanges.contains { change in
            (change.projectID == nil || change.projectID.opaqueID == project?.project.opaqueID) &&
                ProjectionInvalidationRules.changesMedia(change.entityKind, kind: change.kind)
        }
    }
}
