import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import Foundation
import SwiftUI

public struct StorageProject: Identifiable, Hashable, Sendable {
    public let id: String
    public let name: String
    public let archived: Bool
    public let workspacePath: String?

    public init(id: String, name: String, archived: Bool = false, workspacePath: String? = nil) {
        self.id = id; self.name = name; self.archived = archived; self.workspacePath = workspacePath
    }
}

public enum StorageLink: Codable, Hashable, Sendable {
    case ticket(project: String, id: String)
    case request(project: String, id: String)
    case note(project: String, ticket: String, id: String)
    case delivery(DeliveryAlertAddress)
    case ownerInbox(project: String, kind: String, id: String)
    /// One request, and the review that it belonged to when the alert was made.
    case needsYou(project: String, request: String, review: String?)
    case settingsStorage
    case settingsIntegrations
}

public struct StorageSettingsView: View {
    let client: StorageClient
    let projects: [StorageProject]
    let open: (StorageLink) -> Void
    let refreshID: UUID?
    @State private var status: StorageStatus?
    @State private var retention: WatchValue = .null
    @State private var keepCount = ""
    @State private var statusError: String?
    @State private var retentionError: String?
    @State private var action = StorageAction()
    @State private var project: StorageProject?
    @State private var catalogProject: String?
    @State private var readID = UUID()
    @State private var loading = false

    public init(client: StorageClient, projects: [StorageProject], refreshID: UUID? = nil,
                open: @escaping (StorageLink) -> Void) {
        self.client = client
        self.projects = projects
        self.refreshID = refreshID
        self.open = open
    }

    public var body: some View {
        Form {
            health
            backup
            retentionControls
            BackupInventoryView(client: client, projects: currentProjects, latestVerified: status?.verifiedBackup?.backup, refresh: reload)
            if !projects.isEmpty { historicalCatalog }
            if !currentProjects.isEmpty { projectControls }
        }
        .formStyle(.grouped)
        .task(id: StorageRefresh(server: refreshID, local: readID)) { await refresh() }
        .onChange(of: action.result) { _, _ in
            if action.result?.succeeded == true { reload() }
        }
        .storageConfirmation(action, client: client)
        .sheet(item: $project) { project in
            ProjectStorageSheet(client: client, project: project, open: open)
        }
    }

    private var health: some View {
        Section("Storage health") {
            if let statusError { Text(statusError) }
            if loading { ProgressView().controlSize(.small) }
            if let status {
                let latest = status.latest
                LabeledContent("Latest backup", value: latest.text("state")?.capitalized ?? "None recorded")
                StorageFacts(record: latest, fields: ["failure_code"])
                healthMeasures(status)
            }
            if let attention = status?.attention {
                BackupAttentionCard(attention: attention, client: client, action: action, open: open, refresh: reload)
            }
            Button("Refresh storage status", action: reload).disabled(loading)
        }
    }

    private func healthMeasures(_ status: StorageStatus) -> some View {
        Group {
            if let verified = status.verifiedBackup {
                LabeledContent("Last verified backup", value: verified.time.formatted(date: .abbreviated, time: .shortened))
            }
            if let rehearsal = status.rehearsal {
                LabeledContent("Last verified rehearsal", value: rehearsal.time.formatted(date: .abbreviated, time: .shortened))
                    .help("Backup \(rehearsal.backup)")
            }
            if let automatic = status.automaticStatus {
                LabeledContent("Automatic backup", value: automatic)
            }
            if let nextRun = status.nextRun {
                LabeledContent("Next backup", value: nextRun.formatted(date: .abbreviated, time: .shortened))
            }
            bytes("Managed storage", count: status.managedBytes)
            bytes("Retained backup storage", count: status.retainedBytes)
        }
    }

    @ViewBuilder private func bytes(_ title: String, count: Int64?) -> some View {
        if let count {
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
            ForEach(currentProjects, content: projectRow)
        }
    }

    private var currentProjects: [StorageProject] { projects.filter { !$0.archived } }

    @ViewBuilder private var historicalCatalog: some View {
        Section("Historical backup catalogs") {
            Picker("Project access", selection: $catalogProject) {
                Text("Select a project").tag(nil as String?)
                ForEach(projects) { project in Text(project.name).tag(Optional(project.id)) }
            }
        }
        if let catalogProject, projects.contains(where: { $0.id.opaqueID == catalogProject.opaqueID }) {
            MissingStorageView(client: client, project: catalogProject, historical: true, open: open)
                .id(catalogProject.opaqueID)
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

    private func reload() { readID = UUID() }

    private func refresh() async {
        loading = true
        defer { if !Task.isCancelled { loading = false } }
        async let retention = storageReadResult { try await client.read("backup_retention_status") }
        await refreshStatus()
        let retained = await retention
        guard !Task.isCancelled else { return }
        switch retained {
        case .success(let record):
            self.retention = record
            keepCount = record["backup_keep_count"].display ?? ""
            retentionError = nil
        case .failure(let error): retentionError = storageError(error)
        }
    }

    private func refreshStatus() async {
        do {
            let fresh = try await client.storageStatus()
            try Task.checkCancellation()
            status = fresh
            statusError = nil
        } catch where !Task.isCancelled {
            status = nil
            statusError = storageError(error)
        } catch {}
    }
}

private func storageReadResult(_ read: @Sendable () async throws -> WatchValue) async -> Result<WatchValue, Error> {
    do { return .success(try await read()) }
    catch { return .failure(error) }
}
