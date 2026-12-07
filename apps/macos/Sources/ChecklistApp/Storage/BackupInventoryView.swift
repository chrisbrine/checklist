import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct BackupInventoryView: View {
    let client: StorageClient
    let projects: [StorageProject]
    let latestVerified: String?
    @State private var action = StorageAction()
    @State private var plan: BackupPlan?
    @State private var incomplete = false
    @State private var selected: BackupRow?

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
        .sheet(item: $selected) { backup in
            BackupDetailView(client: client, backup: backup, projects: projects, retentionChanged: { plan = nil })
        }
    }

    private func inventory(_ plan: BackupPlan) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            LabeledContent("Eligible to retire", value: String(plan.eligible))
            ForEach(plan.rows, content: backupRow)
            Button(plan.incomplete ? "Retire reviewed incomplete backups…" : "Prune reviewed backups…") {
                action.ask("Retire backups?", "Retire the \(plan.eligible) backups in the reviewed plan.") { try plan.apply() }
            }
            .disabled(plan.eligible == 0 || action.busy || action.pendingCommand != nil)
        }
    }

    private func backupRow(_ row: BackupRow) -> some View {
        LabeledContent {
            Button("Open") { selected = row }
                .accessibilityLabel("Open backup \(row.id)")
        } label: {
            Text(row.id).checklistFont(.bodyStrong)
            Text(row.summary).foregroundStyle(.secondary)
        }
    }

    private func preview(incomplete: Bool) {
        self.incomplete = incomplete
        action.ask(incomplete ? "Inspect incomplete backups?" : "Preview retained backups?",
                   "Checklist will ask the server to check which copies it must keep.") {
            try StorageIntent(incomplete ? "backup_incomplete_preview" : "backup_prune_preview")
        }
    }

    private func acceptPreview() {
        guard let result = action.result, result.succeeded else { return }
        if result.data["snapshots"] != .null {
            plan = BackupPlan(result.data, incomplete: incomplete, latestVerified: latestVerified)
        } else {
            plan = nil
        }
    }
}
