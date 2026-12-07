import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct ProjectStorageSheet: View {
    let client: StorageClient
    let project: StorageProject
    let open: (StorageLink) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack {
                heading(project.name)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            .padding([.top, .horizontal], Spacing.page)
            Form { ProjectStorageSettingsView(client: client, project: project, open: open) }
                .formStyle(.grouped)
        }
        .frame(minWidth: 660, minHeight: 560)
    }
}

public struct ProjectStorageSettingsView: View {
    let client: StorageClient
    let project: StorageProject
    let open: (StorageLink) -> Void
    @State private var settings: WatchValue = .null
    @State private var error: String?
    @State private var loading = false
    @State private var action = StorageAction()
    @State private var archive = ArchiveStoragePolicy()
    @State private var cleanup = ClosedStoragePolicy()

    public init(client: StorageClient, project: StorageProject, open: @escaping (StorageLink) -> Void) {
        self.client = client
        self.project = project
        self.open = open
    }

    public var body: some View {
        Group {
            Section("Project storage") {
                if let error { Text(error) }
                Button("Reload project storage", action: reload).disabled(loading)
                if loading { ProgressView().controlSize(.small) }
                StorageActionStatus(action: action, client: client)
            }
            if ArchiveStoragePolicy.observed(settings["archive_storage"]) != nil {
                archiveControls
            } else if settings != .null {
                Section("Archive storage") {
                    Text("The server hasn’t supplied the current archive policy.").foregroundStyle(.secondary)
                }
            }
            if settings["ticket_cleanup"] != .null {
                cleanupControls
            }
            MissingStorageView(client: client, project: project.id, open: open)
            CleanupReceiptsView(client: client, project: project.id)
            projectExport
        }
        .task(id: project.id) { await refresh() }
        .onChange(of: action.result) { _, _ in
            if action.result?.succeeded == true { reload() }
        }
        .storageConfirmation(action, client: client)
    }

    private func reload() { Task { await refresh() } }

    private var archiveControls: some View {
        Section("Archive storage") {
            Picker("When archiving a ticket", selection: $archive.preset) {
                Text("Clean large managed originals").tag("clean_large_managed_on_archive")
                Text("Keep originals").tag("keep_originals")
            }
            TextField("Large original threshold", text: $archive.threshold)
            TextField("Retained budget", text: $archive.budget)
            Picker("Size unit", selection: $archive.unit) {
                Text("Bytes").tag(Int64(1))
                Text("MiB").tag(Int64(1_048_576))
            }
            Button("Save archive storage…") {
                guard let policy = archive.value else { return }
                confirmPolicy("archive_storage_settings", field: "archive_storage", value: policy)
            }
            .disabled(archive.value == nil || action.busy || action.pendingCommand != nil)
        }
    }

    private var cleanupControls: some View {
        Section("Closed ticket cleanup") {
            Toggle("Delete managed evidence after Done", isOn: $cleanup.done)
            Toggle("Purge unchanged Done and Canceled tickets", isOn: $cleanup.purge)
            Stepper("Keep closed tickets for \(cleanup.days) days", value: $cleanup.days, in: 1...36500)
            Text("Cleanup preserves ticket history for removed evidence. A purge leaves a minimal ticket reference.")
                .foregroundStyle(.secondary)
            Button("Save closed ticket cleanup…") {
                confirmPolicy("project_edit", field: "ticket_cleanup", value: cleanup.value)
            }
            .disabled(action.busy || action.pendingCommand != nil)
        }
    }

    private var projectExport: some View {
        Section("Project export") {
            Button("Prepare project export…") {
                action.ask("Export \(project.name)?", "Prepare the current project’s portable data.") {
                    try StorageIntent("export_project", project: project.id)
                }
            }
            .disabled(action.busy || action.pendingCommand != nil)
            if let result = action.result, result.succeeded, result.data["project"] != .null {
                Button("Save project export…") { saveStorageJSON(result.data, suggestion: "Checklist-project.json") }
            }
        }
    }

    private func confirmPolicy(_ method: String, field: String, value: WatchValue) {
        action.ask("Save project storage settings?", "Apply this change to \(project.name).") {
            try storagePolicyIntent(method, project: project.id, field: field, value: value, observed: settings)
        }
    }

    private func refresh() async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            let fresh = try await client.read(["v1", "projects", project.id, "settings"], project: project.id)
            try Task.checkCancellation()
            settings = fresh
            if let currentArchive = ArchiveStoragePolicy.observed(fresh["archive_storage"]) { archive = currentArchive }
            cleanup = ClosedStoragePolicy(fresh["ticket_cleanup"])
            error = nil
        } catch where !Task.isCancelled { self.error = storageError(error) }
        catch {}
    }
}

func storagePolicyIntent(_ method: String, project: String, field: String,
                         value: WatchValue, observed: WatchValue) throws -> StorageIntent {
    guard observed["id"].string.opaqueID == project.opaqueID,
          let revision = observed["revision"].integer, revision > 0 else { throw ClientError.stale }
    var fields: [String: WatchValue] = ["expected_revision": .integer(revision), field: value]
    if method == "archive_storage_settings" {
        guard let settingsRevision = observed["settings_revision"].integer else { throw ClientError.stale }
        fields["settings_revision"] = .integer(settingsRevision)
    }
    return try StorageIntent(method, project: project, key: field, fields: fields,
                             check: .init(path: ["v1", "projects", project, "settings"],
                                          field: ["revision"], value: .integer(revision)))
}

struct ArchiveStoragePolicy {
    var preset: String
    var threshold: String
    var budget: String
    var unit: Int64

    init(_ value: WatchValue = .null) {
        preset = value["preset"].string ?? "clean_large_managed_on_archive"
        let large = value["large_original_bytes"].integer ?? 20 * 1_048_576
        let retained = value["retained_budget_bytes"].integer ?? 50 * 1_048_576
        unit = large.isMultiple(of: 1_048_576) && retained.isMultiple(of: 1_048_576) ? 1_048_576 : 1
        threshold = String(large / unit)
        budget = String(retained / unit)
    }

    static func observed(_ value: WatchValue) -> Self? {
        guard let preset = value["preset"].string, ["clean_large_managed_on_archive", "keep_originals"].contains(preset),
              let threshold = value["large_original_bytes"].integer, threshold > 0,
              let budget = value["retained_budget_bytes"].integer, budget >= 0 else { return nil }
        return Self(value)
    }

    var value: WatchValue? {
        guard ["clean_large_managed_on_archive", "keep_originals"].contains(preset),
              let threshold = Int64(threshold), let budget = Int64(budget), threshold > 0, budget >= 0 else { return nil }
        let large = threshold.multipliedReportingOverflow(by: unit)
        let retained = budget.multipliedReportingOverflow(by: unit)
        guard !large.overflow, !retained.overflow else { return nil }
        return .object(["preset": .string(preset), "large_original_bytes": .integer(large.partialValue),
                        "retained_budget_bytes": .integer(retained.partialValue)])
    }
}

struct ClosedStoragePolicy {
    var done: Bool
    var purge: Bool
    var days: Int64

    init(_ value: WatchValue = .null) {
        done = value["done_evidence_enabled"].bool ?? true
        purge = value["closed_purge_enabled"].bool ?? true
        days = value["closed_days"].integer ?? 15
    }

    var value: WatchValue {
        .object(["done_evidence_enabled": .boolean(done), "closed_purge_enabled": .boolean(purge), "closed_days": .integer(days)])
    }
}
