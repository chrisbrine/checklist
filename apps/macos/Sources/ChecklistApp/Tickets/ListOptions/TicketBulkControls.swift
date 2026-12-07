import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct TicketBulkControls: View {
    private let model: WatchModel
    private let selected: Set<WatchID>
    private let rows: [WatchRow]
    private let completed: () -> Void
    @State private var mode: TicketBulkMode?
    @State private var pending = false
    @State private var last: TicketBulkReceipt?
    @State private var latest: TicketBulkReceipt?
    @State private var lastProject: String?
    @State private var failure: String?

    package init(model: WatchModel, selected: Set<WatchID>, rows: [WatchRow], completed: @escaping () -> Void) {
        self.model = model
        self.selected = selected
        self.rows = rows
        self.completed = completed
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            actions
            if let latest, latest.project.opaqueID == transport?.project.opaqueID {
                Text("\(latest.targets.count) tickets changed").checklistFont(.callout)
            }
            if let failure { Text(failure).foregroundStyle(.secondary).checklistFont(.caption) }
        }
        .task(id: context) { await reload() }
        .sheet(item: $mode, onDismiss: recheck) { mode in
            if let transport, let name = projectName {
                TicketBulkSheet(transport: transport, projectName: name, mode: mode, completed: didChange)
            }
        }
    }

    @ViewBuilder private var actions: some View {
        if !selected.isEmpty || pending || last != nil {
            HStack {
                if !selected.isEmpty { editButton }
                if pending { recoveryButton }
                else if let last { undoButton(last) }
            }
        }
    }

    private var editButton: some View {
        Button("Change \(selected.count) tickets…", action: startEdit)
            .disabled(transport == nil || selected.count > 200 || model.status != .current || pending)
            .help(project == nil ? "Choose tickets from one project." : "Review the change before applying it.")
    }

    private var recoveryButton: some View {
        Button("Recover bulk changes…") { mode = .recover }.disabled(model.status != .current)
    }

    private func undoButton(_ receipt: TicketBulkReceipt) -> some View {
        Button("Undo last bulk change…") { mode = .undo(receipt) }.disabled(model.status != .current)
    }

    private var project: String? {
        guard !selected.isEmpty else { return model.selectedProject?.project ?? lastProject }
        let projects = Set(selected.map { $0.project.opaqueID })
        return projects.count == 1 ? projects.first?.rawValue : nil
    }

    private var context: BulkReadContext {
        .init(project: project.opaqueID, client: model.client.map(ObjectIdentifier.init), status: model.status)
    }

    private var transport: TicketBulkClient? {
        guard let project, let client = model.client, projectName != nil else { return nil }
        return .init(client: client, project: project)
    }

    private var projectName: String? {
        guard let project else { return nil }
        return model.projects.value?.first { $0.id.project.opaqueID == project.opaqueID }?.title
    }

    private func startEdit() {
        guard let transport, !selected.isEmpty else { return }
        do {
            let targets = try rows.filter { selected.contains($0.id) }.map { try TicketBulkTarget($0, project: transport.project) }
            guard targets.count == selected.count, targets.count <= 200 else { throw ClientError.stale }
            mode = .edit(targets)
        } catch { failure = WatchIssue(error).title }
    }

    private func didChange(_ value: TicketBulkReceipt) {
        latest = value
        lastProject = value.project
        last = value.isUndo ? nil : value
        pending = false
        completed()
    }

    private func recheck() { Task { await reload() } }

    private func reload() async {
        let observed = context
        pending = false; last = nil; failure = nil
        guard let transport, model.status == .current else { return }
        do {
            let recovered = try await transport.hasPending()
            let previous = try await transport.previousReceipt()
            guard !Task.isCancelled, context == observed else { return }
            pending = recovered
            last = previous
        } catch {
            guard !Task.isCancelled, context == observed else { return }
            failure = WatchIssue(error).title
        }
    }
}

private struct BulkReadContext: Equatable {
    let project: OpaqueID?
    let client: ObjectIdentifier?
    let status: StreamStatus
}
