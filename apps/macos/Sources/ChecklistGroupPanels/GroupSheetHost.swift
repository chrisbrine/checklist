import ChecklistGroups
import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

/// Loads a fresh `GroupRecord` read-only, verifies its revision matches the displayed page revision,
/// and mounts the existing native Epic or Triage sheet inside `TicketPanelFrame`.
/// Opening performs reads only — zero command admissions, zero signatures, zero pasteboard writes.
struct GroupSheetHostView: View {
    let client: ChecklistClient
    let route: GroupFormRoute
    let entry: FormEntry
    let onCompleted: @MainActor () -> Void
    let close: () -> Void

    @State private var loadedGroup: GroupRecord?
    @State private var loading = false
    @State private var failure: String?

    private var gateway: GroupGateway { GroupGateway(client: client, project: route.project) }

    var body: some View {
        TicketPanelFrame(key: loadedGroup?.value.text("key") ?? "", title: route.title, entry: entry, close: close) {
            bodyContent
        }
        .task(id: route) { await hydrate() }
    }

    @ViewBuilder private var bodyContent: some View {
        if route.action == .create {
            GroupTextSheet(kind: route.kind, gateway: gateway, group: nil, onCommitted: finish)
        } else if let group = loadedGroup {
            actionView(for: group)
        } else if let failure {
            PanelRetryNotice(message: failure) { Task { await hydrate() } }
        } else if loading {
            ProgressView("Loading \(route.kind.title)…")
        }
    }

    @ViewBuilder private func actionView(for group: GroupRecord) -> some View {
        switch route.action {
        case .create, .edit:
            GroupTextSheet(kind: route.kind, gateway: gateway, group: group, onCommitted: finish)
        case .archive:
            GroupLifecycleDialog(group: group, gateway: gateway, finish: false, refresh: finishRefresh)
        case .finish:
            GroupLifecycleDialog(group: group, gateway: gateway, finish: true, refresh: finishRefresh)
        case .members:
            GroupMembershipSheet(group: group, gateway: gateway, movingOut: false, refresh: finishRefresh)
        case .moveIn:
            GroupMembershipSheet(group: group, gateway: gateway, movingOut: false, refresh: finishRefresh)
        case .moveOut:
            GroupMembershipSheet(group: group, gateway: gateway, movingOut: true, refresh: finishRefresh)
        case .status:
            TriageStatusSheet(group: group, gateway: gateway, refresh: finishRefresh)
        case .orchestrate:
            TriageOrchestrationPanelView(group: group, gateway: gateway)
        }
    }

    private func finish(_ id: WatchID) {
        _ = id
        finishRefresh()
    }

    private func finishRefresh() {
        onCompleted()
        close()
    }

    private func hydrate() async {
        guard route.action != .create, let groupID = route.groupID, let expected = route.expectedRevision else {
            return
        }
        loading = true
        failure = nil
        loadedGroup = nil
        defer { loading = false }
        do {
            let fresh = try await GroupRecordLoader.load(
                gateway: gateway,
                kind: route.kind,
                id: groupID,
                expectedRevision: expected,
                action: route.action
            )
            try Task.checkCancellation()
            loadedGroup = fresh
        } catch is CancellationError {
        } catch {
            failure = GroupOperationError.message(error)
        }
    }
}

/// Pure read-only loader verifying displayed revision and action eligibility before mounting a native group form.
package enum GroupRecordLoader {
    package static func load(
        gateway: GroupGateway,
        kind: ChecklistGroupKind,
        id: String,
        expectedRevision: Int64,
        action: GroupFormRoute.Action
    ) async throws -> GroupRecord {
        let fresh = try await gateway.group(kind, id)
        guard fresh.revision == expectedRevision else { throw ClientError.stale }
        if action == .finish {
            guard fresh.kind == .triage, !fresh.archived, fresh.orchestrated else { throw ClientError.stale }
        }
        if action == .orchestrate || action == .status || action == .moveIn || action == .moveOut {
            guard !fresh.archived else { throw ClientError.stale }
        }
        return fresh
    }
}
