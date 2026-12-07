import ChecklistOwner
import ChecklistStyle
import Foundation
import SwiftUI

public struct StorageProject: Identifiable, Hashable, Sendable {
    public let id: String
    public let name: String

    public init(id: String, name: String) {
        self.id = id
        self.name = name
    }
}

public enum StorageLink: Codable, Hashable, Sendable {
    case ticket(project: String, id: String)
    case request(project: String, id: String)
    case note(project: String, ticket: String, id: String)
    case ownerInbox(project: String, kind: String, id: String)
    case settingsStorage
}

public struct StorageSettingsView: View {
    let client: StorageClient
    let projects: [StorageProject]
    let open: (StorageLink) -> Void
    @State private var status: WatchValue = .null
    @State private var retention: WatchValue = .null
    @State private var keepCount = ""
    @State private var statusError: String?
    @State private var retentionError: String?
    @State private var action = StorageAction()
    @State private var project: StorageProject?
    @State private var loading = false

    public init(client: StorageClient, projects: [StorageProject], open: @escaping (StorageLink) -> Void) {
        self.client = client
        self.projects = projects
        self.open = open
    }

    public var body: some View {
        Form {
            health
            backup
            retentionControls
            BackupInventoryView(client: client, projects: projects, latestVerified: latestVerified)
            if !projects.isEmpty { projectControls }
        }
        .formStyle(.grouped)
        .task { await refresh() }
        .onChange(of: action.result) { _, _ in
            if action.result?.succeeded == true { Task { await refresh() } }
        }
        .storageConfirmation(action, client: client)
        .sheet(item: $project) { project in
            ProjectStorageSheet(client: client, project: project, open: open)
        }
    }

    private var latestVerified: String? {
        if let id = status["last_verified_backup"]["backup_id"].string { return id }
        return status["latest"]["state"].string == "complete" ? status["latest"]["backup_id"].string : nil
    }

    private var health: some View {
        Section("Storage health") {
            if let statusError { Text(statusError) }
            if loading { ProgressView().controlSize(.small) }
            let latest = status["latest"]
            if status != .null {
                LabeledContent("Latest backup", value: latest.text("state")?.capitalized ?? "None recorded")
                StorageFacts(record: latest, fields: ["failure_code"])
                healthMeasures(latest)
            }
            if BackupAttention(latest) != nil {
                BackupAttentionCard(latest: latest, action: action, open: open)
            }
            Button("Refresh storage status") { Task { await refresh() } }.disabled(loading)
        }
    }

    private func healthMeasures(_ latest: WatchValue) -> some View {
        Group {
            if let verified = status["last_verified_backup"]["verified_at"].string ?? latest["verified_at"].string {
                LabeledContent("Last verified backup", value: verified)
            }
            if let rehearsal = status["last_verified_rehearsal"]["verified_at"].string {
                LabeledContent("Last verified rehearsal", value: rehearsal)
            }
            if let automatic = status["automatic_backup"]["status"].string {
                LabeledContent("Automatic backup", value: automatic.capitalized)
            }
            StorageFacts(record: status["automatic_backup"], fields: ["next_run_at"])
            bytes("Managed storage", key: "managed_bytes")
            bytes("Retained backup storage", key: "retained_bytes")
        }
    }

    @ViewBuilder private func bytes(_ title: String, key: String) -> some View {
        if let count = status[key].integer, count >= 0 {
            LabeledContent(title, value: ByteCountFormatter.string(fromByteCount: count, countStyle: .file))
        }
    }

    private var backup: some View {
        Section("Backup & recovery") {
            Button("Create verified backup…") {
                action.ask("Create verified backup?", "Back up this installation on the server and verify the captured data.") {
                    try StorageIntent("backup_create")
                }
            }
            .disabled(action.busy || action.pendingCommand != nil)
            StorageActionStatus(action: action, client: client)
            if let result = action.result, result.succeeded {
                StorageFacts(record: result.data, fields: ["backup_id", "verified_at", "logical_bytes", "manifest_sha256"])
            }
        }
    }

    private var retentionControls: some View {
        Section("Backup retention") {
            if let retentionError { Text(retentionError) }
            if retention != .null {
                TextField("Verified backups to keep", text: $keepCount)
                StorageFacts(record: retention, fields: ["automatic_prune", "pin_count", "prune_pending", "retry_due"])
                StorageFacts(record: retention["last_result"], fields: ["status", "moved_count", "retained_count", "occurred_at"])
                retentionHistory
                Button("Save retention rule…") { confirmRetention() }
                    .disabled(Int32(keepCount).map { $0 < 1 || Int64($0) == retention["backup_keep_count"].integer } ?? true)
                    .disabled(action.busy || action.pendingCommand != nil)
            }
        }
    }

    @ViewBuilder private var retentionHistory: some View {
        let history = retention["history"].array
        if !history.isEmpty {
            DisclosureGroup("Automatic retention history") {
                ForEach(Array(history.enumerated()), id: \.offset) { _, result in
                    StorageFacts(record: result, fields: ["occurred_at", "status", "moved_count", "error_code"])
                }
            }
        }
    }

    private var projectControls: some View {
        Section("Project storage") {
            ForEach(projects, content: projectRow)
        }
    }

    private func projectRow(_ project: StorageProject) -> some View {
        LabeledContent(project.name) { Button("Open storage") { self.project = project } }
    }

    private func confirmRetention() {
        guard let count = Int32(keepCount), count > 0, let previous = retention["backup_keep_count"].integer else { return }
        action.ask("Save backup retention?", "Keep \(count) verified backups. A decrease queues server pruning.") {
            try StorageIntent("backup_retention_set", fields: ["backup_keep_count": .integer(Int64(count))],
                              check: .init(path: ["v1", "queries", "backup_retention_get"],
                                           field: ["backup_keep_count"], value: .integer(previous)))
        }
    }

    private func refresh() async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        async let status = storageReadResult { try await client.read("storage_status") }
        async let retention = storageReadResult { try await client.read("backup_retention_status") }
        switch await status {
        case .success(let record): self.status = record; statusError = nil
        case .failure(let error): statusError = storageError(error)
        }
        switch await retention {
        case .success(let record):
            self.retention = record
            keepCount = record["backup_keep_count"].display ?? ""
            retentionError = nil
        case .failure(let error): retentionError = storageError(error)
        }
    }
}

private func storageReadResult(_ read: @Sendable () async throws -> WatchValue) async -> Result<WatchValue, Error> {
    do { return .success(try await read()) }
    catch { return .failure(error) }
}

struct BackupAttention: Equatable {
    let id: String

    init?(_ latest: WatchValue) {
        guard latest["state"].string == "incomplete", latest["failure_code"].string == "NOT_FOUND",
              latest["attention_dismissed_at"] == .null, let id = latest["backup_id"].string else { return nil }
        self.id = id
    }

    func dismiss() throws -> StorageIntent {
        try StorageIntent("backup_attention_dismiss", key: id, fields: ["failure_id": .string(id)],
                          check: .init(path: ["v1", "queries", "storage_status"],
                                       field: ["latest", "backup_id"], value: .string(id)))
    }
}

public struct StorageBackupAttentionView: View {
    let client: StorageClient
    let open: (StorageLink) -> Void
    let refreshID: UUID?
    @State private var latest: WatchValue = .null
    @State private var action = StorageAction()

    public init(client: StorageClient, refreshID: UUID? = nil, open: @escaping (StorageLink) -> Void) {
        self.client = client
        self.open = open
        self.refreshID = refreshID
    }

    public var body: some View {
        Group {
            if BackupAttention(latest) != nil {
                card
            }
        }
        .task(id: refreshID) { await refresh() }
    }

    private var card: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            BackupAttentionCard(latest: latest, action: action, open: open, showSettingsLink: true)
            StorageActionStatus(action: action, client: client)
        }
        .checklistCard(padding: Spacing.control)
        .storageConfirmation(action, client: client)
        .onChange(of: action.result) { _, _ in
            if action.result?.succeeded == true { reload() }
        }
    }

    private func reload() { Task { await refresh() } }

    private func refresh() async {
        if let status = try? await client.read("storage_status") { latest = status["latest"] }
    }
}

private struct BackupAttentionCard: View {
    let latest: WatchValue
    let action: StorageAction
    let open: (StorageLink) -> Void
    var showSettingsLink = false

    var body: some View {
        if let attention = BackupAttention(latest) {
            Label("Backup needs attention", systemImage: "exclamationmark.triangle")
                .checklistFont(.bodyStrong)
            Text("Backup \(attention.id) failed because required storage was missing.")
            if let project = latest["project_id"].string { links(project) }
            if showSettingsLink { settingsLink }
            Button("Dismiss backup alert…") {
                action.ask("Dismiss backup alert?", "The backup failure stays in its server history.") { try attention.dismiss() }
            }
            .disabled(action.busy || action.pendingCommand != nil)
        }
    }

    private var settingsLink: some View {
        Button("Open Storage settings") { open(.settingsStorage) }
    }

    private func links(_ project: String) -> some View {
        Group {
            if let ticket = latest["task_id"].string {
                Button("Open affected ticket") { open(.ticket(project: project, id: ticket)) }
                noteLink(project, ticket: ticket)
            }
            if let request = latest["request_id"].string {
                Button("Open request") { open(.request(project: project, id: request)) }
            }
        }
    }

    @ViewBuilder private func noteLink(_ project: String, ticket: String) -> some View {
        if let note = latest["note_id"].string {
            Button("Open note") { open(.note(project: project, ticket: ticket, id: note)) }
        }
    }
}
