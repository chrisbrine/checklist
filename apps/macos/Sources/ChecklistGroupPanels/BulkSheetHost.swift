import ChecklistGroups
import ChecklistListOptions
import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWatchCore
import SwiftUI

/// Resolves display metadata read-only and mounts `TicketBulkSheet` with `entry: .page` and NO auto-preview.
/// Opening, choosing a bulk kind, changing choices, and reloading perform ZERO command admissions or signatures.
struct BulkSheetHostView: View {
    let client: ChecklistClient
    let route: BulkFormRoute
    let entry: FormEntry
    let onCompleted: @MainActor () -> Void
    let close: () -> Void

    @State private var loaded: LoadedBulkState?
    @State private var loading = false
    @State private var failure: String?

    private var transport: TicketBulkClient { TicketBulkClient(client: client, project: route.project) }
    private var commitEntry: CommitEntry { entry == .page ? .page : .native }

    var body: some View {
        TicketPanelFrame(key: "", title: route.title, entry: entry, close: close) {
            bodyContent
        }
        .task(id: route) { await hydrate() }
    }

    @ViewBuilder private var bodyContent: some View {
        if let loaded {
            TicketBulkSheet(
                transport: transport,
                projectName: loaded.projectName,
                mode: loaded.mode,
                presentation: TicketBulkPresentation(initialKind: loaded.initialKind, entry: commitEntry),
                completed: finish
            )
        } else if let failure {
            PanelRetryNotice(message: failure) { Task { await hydrate() } }
        } else if loading {
            ProgressView("Preparing bulk form…")
        }
    }

    private func finish(_ receipt: TicketBulkReceipt) {
        _ = receipt
        onCompleted()
        close()
    }

    private func hydrate() async {
        loading = true
        failure = nil
        loaded = nil
        defer { loading = false }
        do {
            let state = try await BulkTargetResolver.prepare(client: client, route: route)
            try Task.checkCancellation()
            loaded = state
        } catch is CancellationError {
        } catch {
            failure = BulkTargetResolver.message(error)
        }
    }
}

/// Resolved read-only state ready to mount `TicketBulkSheet` without running any preview or signature.
package struct LoadedBulkState: Sendable {
    package let projectName: String
    package let mode: TicketBulkMode
    package let initialKind: TicketBulkKind

    package init(projectName: String, mode: TicketBulkMode, initialKind: TicketBulkKind) {
        self.projectName = projectName
        self.mode = mode
        self.initialKind = initialKind
    }
}

/// Read-only target and project resolver for `ChecklistGroupPanels`. Never calls admissions or signing endpoints.
package enum BulkTargetResolver {
    package enum ResolutionError: Error {
        case noPreviousReceipt
    }

    package static func prepare(client: ChecklistClient, route: BulkFormRoute) async throws -> LoadedBulkState {
        let projectName = await readProjectName(client: client, project: route.project)
        let bulkClient = TicketBulkClient(client: client, project: route.project)
        switch route.kind {
        case .recover:
            return LoadedBulkState(projectName: projectName, mode: .recover, initialKind: .status)
        case .undo:
            guard let receipt = try await bulkClient.previousReceipt() else {
                throw ResolutionError.noPreviousReceipt
            }
            return LoadedBulkState(projectName: projectName, mode: .undo(receipt), initialKind: .status)
        case let .edit(kind, targets):
            let resolved = try await resolveTargets(client: client, project: route.project, targets: targets)
            return LoadedBulkState(projectName: projectName, mode: .edit(resolved), initialKind: kind)
        }
    }

    package static func message(_ error: Error) -> String {
        if case ResolutionError.noPreviousReceipt = error {
            return "There is no recent bulk change to undo in this project."
        }
        return WatchIssue(error).title
    }

    /// Reads display keys for up to 200 tickets in chunks of 50 while keeping exact displayed revisions.
    package static func resolveTargets(
        client: ChecklistClient,
        project: String,
        targets: [BulkFormRoute.CheckedTarget]
    ) async throws -> [TicketBulkTarget] {
        let keys = await readKeys(client: client, project: project, ids: targets.map(\.id))
        return try targets.map { item in
            let key = keys[item.id.opaqueID] ?? item.id
            return try TicketBulkTarget(task: item.id, key: key, revision: item.revision)
        }
    }

    private static func readProjectName(client: ChecklistClient, project: String) async -> String {
        let gateway = GroupGateway(client: client, project: project)
        if let settings = try? await gateway.read("settings"), let name = settings.text("name") {
            return name
        }
        return project
    }

    private static func readKeys(client: ChecklistClient, project: String, ids: [String]) async -> [OpaqueID: String] {
        let gateway = GroupGateway(client: client, project: project)
        var found: [OpaqueID: String] = [:]
        let chunkSize = 50
        for start in stride(from: 0, to: ids.count, by: chunkSize) {
            let chunk = Array(ids[start..<min(start + chunkSize, ids.count)])
            let query = WatchQuery(project: project)
            guard let request = try? query.deltaRequest(ids: chunk),
                  let reply = try? await gateway.read(request) else { continue }
            collectKeys(from: reply, into: &found)
        }
        return found
    }

    private static func collectKeys(from reply: WatchValue, into found: inout [OpaqueID: String]) {
        let rows = reply["tasks"].array + reply["rows"].array
        for row in rows {
            if let id = row.text("id"), let key = row.text("key") {
                found[id.opaqueID] = key
            }
        }
    }
}
