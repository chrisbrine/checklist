import AppKit
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct BackupDetailView: View {
    let client: StorageClient
    let backup: BackupRow
    let projects: [StorageProject]
    var scope: InstallationScope?
    var latestVerified: String?
    var storageChanged: () -> Void = {}
    @Environment(\.dismiss) private var dismiss
    @State private var action = StorageAction()
    @State private var detail: WatchValue = .null
    @State private var loadError: String?
    @State private var preview: BackupRestorePreview?
    @State private var reviewingRestore: BackupRestorePreview?
    @State private var project: String?
    @State private var portable: PortableBackupExport?
    @State private var exporting = false
    @State private var exportMessage: String?
    @State private var pinReceipt: WatchValue = .null

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack {
                heading("Backup details")
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            .padding([.top, .horizontal], Spacing.page)
            Form {
                backupSummary
                backupActions
                if backup.available { recovery }
                if backup.available, !projects.isEmpty { export }
                StorageActionStatus(action: action, client: client)
                if let result = action.result, result.succeeded {
                    StorageFacts(record: result.data, fields: ["restore_id", "export_id", "manifest_id", "manifest_sha256", "part_count"])
                }
            }
            .formStyle(.grouped)
        }
        .frame(minWidth: 640, minHeight: 540)
        .task { if backup.available { await load() } }
        .onChange(of: action.result) { _, _ in acceptResult() }
        .storageConfirmation(action, client: client)
        .sheet(item: $reviewingRestore) { preview in
            BackupRestoreSheet(preview: preview) { confirmRestore(preview) }
        }
    }

    private var backupSummary: some View {
        Section("Backup") {
            LabeledContent("Backup ID", value: backup.id).textSelection(.enabled)
            Text(backup.summary).foregroundStyle(.secondary)
            StorageFacts(record: detail, fields: ["captured_at", "verified_at", "manifest_sha256", "object_count", "logical_bytes"])
            if let loadError { Text(loadError) }
            if backup.available { Button("Reload backup", action: reload) }
        }
    }

    private var backupActions: some View {
        Section("Retention") {
            Button(isPinned ? "Unpin backup…" : "Pin backup…", action: confirmPin)
            if hasHistoricalProtection {
                Button("Retire historical protection…", action: confirmRetirement)
            }
        }
        .disabled(action.busy || action.pendingCommand != nil)
    }

    private var isPinned: Bool { pinReceipt["pinned"].bool ?? backup.pinned }

    private var hasHistoricalProtection: Bool {
        backup.canRetireProtection(latestVerified: latestVerified) &&
            (pinReceipt == .null || pinReceipt["upgrade_protection"].string == "historical")
    }

    private func confirmPin() {
        action.ask(isPinned ? "Unpin backup?" : "Pin backup?",
                   "Change the retention pin on this exact backup.") { try backup.pin(set: !isPinned, scope: scope) }
    }

    private func confirmRetirement() {
        action.ask("Retire historical protection?", "Remove upgrade protection from \(backup.id). A new preview is required to retire its files.") {
            try backup.pin(set: false, retireHistoricalProtection: true, scope: scope, latestVerified: latestVerified)
        }
    }

    private var recovery: some View {
        Section("Restore") {
            Button("Preview restore…") {
                action.ask("Verify backup for restore?", "The server will verify a disposable copy and return its manifest.") {
                    try StorageIntent("restore_preview", key: backup.id, fields: ["backup_id": .string(backup.id)])
                }
            }
            .disabled(detail["manifest_sha256"].string == nil)
            if let preview {
                Button("Review verified backup") { reviewingRestore = preview }
            }
        }
        .disabled(action.busy || action.pendingCommand != nil)
    }

    private func confirmRestore(_ preview: BackupRestorePreview) {
        reviewingRestore = nil
        Task { await action.submitReviewed(using: client) { try preview.prepare() } }
    }

    private var export: some View {
        Section("Portable export") {
            Picker("Project", selection: $project) {
                Text("Select a project").tag(nil as String?)
                ForEach(projects) { project in Text(project.name).tag(Optional(project.id)) }
            }
            .disabled(action.busy || action.pendingCommand != nil || exporting)
            Button("Prepare portable export…", action: confirmExport)
                .disabled(project == nil || action.busy || action.pendingCommand != nil || exporting)
            if let portable {
                Button("Save portable export…") { saveExport(portable) }.disabled(exporting)
            }
            if exporting { ProgressView().controlSize(.small) }
            if let exportMessage { Text(exportMessage) }
        }
    }

    private func confirmExport() {
        guard let project else { return }
        action.ask("Prepare portable export?", "Export the selected project from this backup using the server’s portable format.") {
            try StorageIntent(backup: backup.id, project: project, fields: ["format_version": .integer(1)])
        }
    }

    private func saveExport(_ portable: PortableBackupExport) { Task { await save(portable) } }

    private func reload() { Task { await load() } }

    private func save(_ portable: PortableBackupExport) async {
        guard !exporting else { return }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.prompt = "Save Export Here"
        guard panel.runModal() == .OK, let folder = panel.url else { return }
        exporting = true
        defer { exporting = false }
        do {
            try await portable.save(using: client, to: folder)
            exportMessage = "Portable export saved."
        } catch { exportMessage = storageError(error) }
    }

    private func load() async {
        do {
            detail = try await client.read(["v1", "backups", backup.id])
            loadError = nil
        } catch { loadError = storageError(error) }
    }

    private func acceptResult() {
        guard let result = action.result, result.succeeded else { return }
        if let digest = detail["manifest_sha256"].string,
           let validated = BackupRestorePreview(result.data, backup: backup.id, digest: digest) {
            preview = validated
            reviewingRestore = validated
            storageChanged()
        }
        if let project = action.target?.projectID,
           let export = PortableBackupExport(result.data, project: project) { portable = export }
        if result.data["backup_id"].string == backup.id, result.data["pinned"].bool != nil {
            pinReceipt = result.data
            storageChanged()
        }
    }
}

struct BackupRestoreSheet: View {
    let preview: BackupRestorePreview
    let prepare: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            heading("Restore preview")
            Text("Preparing a restored copy preserves the active store. Recovery requires a new installation identity.")
                .foregroundStyle(.secondary)
            ScrollView { restoreFacts }
            Divider()
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Prepare restored copy", action: prepare).buttonStyle(.borderedProminent)
            }
        }
        .padding(Spacing.page)
        .frame(minWidth: 620, minHeight: 560)
    }

    private var restoreFacts: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            StorageFacts(record: preview.facts, fields: ["manifest_sha256", "captured_at", "verified_at", "project_count",
                                                         "managed_files", "managed_bytes", "unavailable_count", "external_reference_count"])
            projects
            let families = preview.facts["record_families"]
            section("Record families") { StorageFacts(record: families, fields: families.fields.keys.sorted()) }
            unavailable
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private var projects: some View {
        let rows = preview.facts["projects"].array
        if !rows.isEmpty {
            section("Projects in this backup") {
                ForEach(Array(rows.enumerated()), id: \.offset) { _, project in
                    Text(project.text("name", "id") ?? "Unnamed project")
                }
            }
        }
    }

    @ViewBuilder private var unavailable: some View {
        let rows = preview.facts["unavailable"].array
        if !rows.isEmpty {
            section("Unavailable content") { ForEach(Array(rows.enumerated()), id: \.offset, content: unavailableRow) }
        }
    }

    private func unavailableRow(_ row: (offset: Int, element: WatchValue)) -> some View {
        let item = row.element
        return LabeledContent(item["reason"].display ?? "Unavailable", value: item["authority"].display ?? "")
            .foregroundStyle(.secondary)
    }
}

struct StorageFacts: View {
    let record: WatchValue
    let fields: [String]

    var body: some View {
        ForEach(fields, id: \.self) { field in
            if let value = record[field].display {
                LabeledContent(field.replacingOccurrences(of: "_", with: " ").capitalized, value: value)
                    .textSelection(.enabled)
            }
        }
    }
}
