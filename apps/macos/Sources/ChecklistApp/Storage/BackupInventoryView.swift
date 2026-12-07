import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct BackupInventoryView: View {
    let client: StorageClient
    let projects: [StorageProject]
    let latestVerified: String?
    let refresh: () -> Void
    @State private var action = StorageAction()
    @State private var plan: BackupPlan?
    @State private var selected: BackupDetailSelection?

    var body: some View {
        Section("Retained backups") {
            HStack {
                Button("Preview retained backups") { preview(incomplete: false) }
                Button("Inspect incomplete backups") { preview(incomplete: true) }
            }
            .disabled(action.busy || action.pendingCommand != nil)
            StorageActionStatus(action: action, client: client)
            if let plan { inventory(plan) }
        }
        .onChange(of: action.result) { _, _ in acceptPreview() }
        .onChange(of: latestVerified) { _, _ in plan = nil }
        .storageConfirmation(action, client: client)
        .sheet(item: $selected) { chosen in
            BackupDetailView(client: client, backup: chosen.backup, projects: projects, scope: chosen.scope,
                             latestVerified: latestVerified, storageChanged: inventoryChanged)
        }
    }

    private func inventory(_ plan: BackupPlan) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            LabeledContent("Eligible to retire", value: String(plan.eligible))
            ForEach(plan.rows) { backupRow($0, scope: plan.scope) }
            Button(plan.incomplete ? "Retire reviewed incomplete backups…" : "Prune reviewed backups…") {
                action.ask("Retire backups?", "Retire the \(plan.eligible) backups in the reviewed plan.") { try plan.apply() }
            }
            .disabled(plan.eligible == 0 || action.busy || action.pendingCommand != nil)
        }
    }

    private func backupRow(_ row: BackupRow, scope: InstallationScope?) -> some View {
        LabeledContent {
            Button("Open") { selected = .init(backup: row, scope: scope) }
                .accessibilityLabel("Open backup \(row.id)")
        } label: {
            Text(row.id).checklistFont(.bodyStrong)
            Text(row.summary).foregroundStyle(.secondary)
        }
    }

    private func preview(incomplete: Bool) {
        plan = nil
        action.ask(incomplete ? "Inspect incomplete backups?" : "Preview retained backups?",
                   "Checklist will ask the server to check which copies it must keep.") {
            try StorageIntent(incomplete ? "backup_incomplete_preview" : "backup_prune_preview")
        }
    }

    private func acceptPreview() {
        guard let result = action.result, result.succeeded else { return }
        let method = action.target?.form
        guard method == "backup_incomplete_preview" || method == "backup_prune_preview" else {
            inventoryChanged()
            return
        }
        plan = BackupPlan(result.data, incomplete: method == "backup_incomplete_preview", latestVerified: latestVerified,
                          scope: action.confirmedScope)
    }

    private func inventoryChanged() {
        plan = nil
        refresh()
    }
}

private struct BackupDetailSelection: Identifiable {
    let backup: BackupRow
    let scope: InstallationScope?
    var id: OpaqueID { backup.id.opaqueID }
}
