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
    let admissionChanged: Bool
    let storageChanged: Bool
    let integrationChanged: Bool
    let messageOnly: Bool
    let singleTaskPatch: WatchID?
    private let rawChanges: [ResourceInvalidation]

    init(_ bootstrap: WorkspaceBootstrap?, _ changes: [ResourceInvalidation]) {
        self.bootstrap = bootstrap != nil
        rawChanges = changes
        global = bootstrap != nil || changes.contains { $0.projectID == nil && !Self.isNonGlobalEvent($0) }
        revoked = Set(changes.filter { ["grant_revoked", "scope_revoked"].contains($0.kind) }
            .compactMap { $0.projectID.opaqueID })
        affected = Set(changes.compactMap { $0.projectID.opaqueID })
        grantChanged = changes.contains { $0.entityKind == "grant" }
        refreshProjects = global || !revoked.isEmpty || changes.contains {
            ["project", "grant"].contains($0.entityKind ?? "")
        }
        changed = bootstrap != nil || changes.contains { !Self.isNonGlobalEvent($0) }
        admissionChanged = bootstrap != nil || grantChanged || !revoked.isEmpty ||
            changes.contains(where: ProjectionInvalidationRules.changesAdmission)
        storageChanged = Self.hasStorageChange(changes, bootstrap: bootstrap != nil, grantChanged: grantChanged, revoked: !revoked.isEmpty)
        integrationChanged = Self.hasIntegrationChange(changes, bootstrap: bootstrap != nil, grantChanged: grantChanged, revoked: !revoked.isEmpty)
        messageOnly = Self.isMessageOnly(changes, global: global, revoked: revoked, grantChanged: grantChanged)
        singleTaskPatch = Self.resolveSingleTaskPatch(changes, global: global, revoked: revoked, grantChanged: grantChanged)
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

    private static func isScoped(_ changes: [ResourceInvalidation], global: Bool, revoked: Set<OpaqueID>, grantChanged: Bool) -> Bool {
        !global && revoked.isEmpty && !grantChanged && !changes.isEmpty
    }

    private static func isMessageOnly(_ changes: [ResourceInvalidation], global: Bool, revoked: Set<OpaqueID>, grantChanged: Bool) -> Bool {
        isScoped(changes, global: global, revoked: revoked, grantChanged: grantChanged)
            && changes.allSatisfy { ["message", "delivery"].contains($0.entityKind ?? "") }
    }

    private static func resolveSingleTaskPatch(_ changes: [ResourceInvalidation], global: Bool, revoked: Set<OpaqueID>, grantChanged: Bool) -> WatchID? {
        guard isScoped(changes, global: global, revoked: revoked, grantChanged: grantChanged) else { return nil }
        var target: WatchID?
        for change in changes {
            guard ["task", "ticket"].contains(change.entityKind ?? ""),
                  let project = change.projectID, let entity = change.entityID else { return nil }
            let id = WatchID(project, entity)
            if let existing = target, existing != id { return nil }
            target = id
        }
        return target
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

    func reloadListing(project: WatchID?) -> Bool {
        if messageOnly { return false }
        return global || !revoked.isEmpty || (project.map { affected.contains($0.project.opaqueID) } ?? !affected.isEmpty)
    }

    func affectsDetail(_ entry: WatchNavigation.Entry, detailIsLoading: Bool) -> Bool {
        if global || ((grantChanged || !revoked.isEmpty) && detailIsLoading) { return true }
        let project = entry.destination.id.project.opaqueID
        guard affected.contains(project) else { return false }
        let targetID = entry.destination.id.id.opaqueID
        let projectChanges = rawChanges.filter { $0.projectID.opaqueID == project }
        switch entry.destination {
        case .ticket: return Self.affectsTicket(targetID, in: projectChanges)
        case .triage: return Self.affectsTriage(targetID, in: projectChanges)
        case .epic: return projectChanges.contains { !["message", "delivery"].contains($0.entityKind ?? "") }
        default: return true
        }
    }

    private static func affectsTicket(_ targetID: OpaqueID, in changes: [ResourceInvalidation]) -> Bool {
        changes.contains { change in
            guard let kind = change.entityKind else { return true }
            if ["task", "ticket"].contains(kind), let entity = change.entityID { return entity.opaqueID == targetID }
            if kind == "message" { return true }
            if kind == "delivery" { return change.delivery?.task_id == targetID || change.delivery == nil }
            return true
        }
    }

    private static func affectsTriage(_ targetID: OpaqueID, in changes: [ResourceInvalidation]) -> Bool {
        changes.contains { change in
            guard let kind = change.entityKind else { return true }
            if kind == "triage", let entity = change.entityID { return entity.opaqueID == targetID }
            if kind == "message" { return true }
            if kind == "delivery" { return change.delivery == nil }
            return true
        }
    }
}

@MainActor
struct WatchReconciliation {
    let watcher: WatchModel
    let listing: Bool
    let refresh: UUID?
}
