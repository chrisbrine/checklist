import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct TicketCleanupView: View {
    let client: StorageClient
    let project: String
    let ticket: String
    let didChange: () -> Void
    @State private var listing: WatchValue = .null
    @State private var ticketRecord: WatchValue = .null
    @State private var selection: CleanupRow?
    @State private var loading = false
    @State private var error: String?
    @State private var action = StorageAction()

    public init(client: StorageClient, project: String, ticket: String, didChange: @escaping () -> Void) {
        self.client = client
        self.project = project
        self.ticket = ticket
        self.didChange = didChange
    }

    public var body: some View {
        Section("Archive cleanup") {
            Button("Refresh cleanup jobs", action: reload).disabled(loading)
            if loading { ProgressView().controlSize(.small) }
            if let error { Text(error) }
            ForEach(listing["cleanup_jobs"].array.compactMap(CleanupRow.init), content: jobRow)
            if ticketRecord["archived"].bool == true {
                Button("Undo archive…", action: confirmUndo).disabled(action.busy || action.pendingCommand != nil)
            }
            StorageActionStatus(action: action, client: client)
        }
        .task(id: [project, ticket]) { await refresh() }
        .storageConfirmation(action, client: client)
        .onChange(of: action.result) { _, _ in
            if action.result?.succeeded == true { didChange(); reload() }
        }
        .sheet(item: $selection, onDismiss: reload) { row in
            CleanupJobDetail(client: client, project: project, ticket: ticket, row: row)
        }
    }

    private func jobRow(_ row: CleanupRow) -> some View {
        LabeledContent(row.data.text("state")?.capitalized ?? "Cleanup job") {
            Button("Open job") { selection = row }
        }
    }

    private func confirmUndo() {
        action.ask("Undo archive?", "Reopen the ticket and cancel any cleanup that the server can still stop.") {
            try TicketStorageIntent.undo(project: project, ticket: ticket, observed: ticketRecord)
        }
    }

    private func reload() { Task { await refresh() } }

    private func refresh() async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            async let jobs = client.read("cleanup_job_list", project: project, fields: ["task_id": ticket])
            async let exact = client.read(["v1", "projects", project, "tickets", ticket], project: project)
            (listing, ticketRecord) = try await (jobs, exact)
            error = nil
        } catch { self.error = storageError(error) }
    }
}

private struct CleanupJobDetail: View {
    let client: StorageClient
    let project: String
    let ticket: String
    let row: CleanupRow
    @Environment(\.dismiss) private var dismiss
    @State private var detail: WatchValue = .null
    @State private var action = StorageAction()
    @State private var error: String?

    var body: some View {
        Form {
            Section("Cleanup job") {
                LabeledContent("Job", value: row.id).textSelection(.enabled)
                StorageFacts(record: detail, fields: ["state", "not_before", "selected_logical_original_bytes",
                                                      "removed_logical_original_bytes", "physical_reclamation"])
                if let error { Text(error) }
                Button("Reload job", action: reload)
                if detail["can_cancel_remaining"].bool == true { jobButton(retry: false) }
                if detail["state"].string == "suspended" { jobButton(retry: true) }
                StorageActionStatus(action: action, client: client)
            }
            results
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .formStyle(.grouped)
        .frame(minWidth: 640, minHeight: 460)
        .task { await refresh() }
        .storageConfirmation(action, client: client)
        .onChange(of: action.result) { _, _ in
            if action.result?.succeeded == true { reload() }
        }
    }

    private var results: some View {
        Section("Results") {
            ForEach(Array(detail["items"].array.enumerated()), id: \.offset) { _, item in
                StorageFacts(record: item, fields: ["attachment_id", "state", "reason", "logical_bytes"])
            }
        }
    }

    private func reload() { Task { await refresh() } }

    private func jobButton(retry: Bool) -> some View {
        Button(retry ? "Retry cleanup…" : "Cancel remaining cleanup…") {
            action.ask(retry ? "Retry cleanup?" : "Cancel remaining cleanup?", "This change applies to job \(row.id).") {
                try TicketStorageIntent.job(project: project, ticket: ticket, observed: detail, retry: retry)
            }
        }
        .disabled(action.busy || action.pendingCommand != nil)
    }

    private func refresh() async {
        do {
            detail = try await client.read("cleanup_job_get", project: project, fields: ["cleanup_job_id": row.id])
            error = nil
        } catch { self.error = storageError(error) }
    }
}

package enum TicketStorageIntent {
    package static func job(project: String, ticket: String, observed: WatchValue, retry: Bool) throws -> StorageIntent {
        guard observed["project_id"].string.opaqueID == project.opaqueID,
              observed["task_id"].string.opaqueID == ticket.opaqueID,
              let id = observed["id"].string, let revision = observed["revision"].integer,
              retry ? observed["state"].string == "suspended" : observed["can_cancel_remaining"].bool == true else {
            throw ClientError.stale
        }
        let check = StorageIntent.Check(path: ["v1", "queries", "cleanup_job_get"],
                                       query: ["project_id": project, "cleanup_job_id": id],
                                       field: ["revision"], value: .integer(revision))
        return try StorageIntent(retry ? "cleanup_job_retry" : "cleanup_job_cancel", project: project, key: id,
                                 fields: ["cleanup_job_id": .string(id), "expected_revision": .integer(revision)], check: check)
    }

    package static func undo(project: String, ticket: String, observed: WatchValue) throws -> StorageIntent {
        guard observed["id"].string.opaqueID == ticket.opaqueID, observed["archived"].bool == true,
              let revision = observed["revision"].integer else { throw ClientError.stale }
        let check = StorageIntent.Check(path: ["v1", "projects", project, "tickets", ticket],
                                       field: ["revision"], value: .integer(revision))
        return try StorageIntent("task_archive", project: project, key: ticket,
                                 fields: ["task_id": .string(ticket), "expected_revision": .integer(revision),
                                          "action": .string("unarchive"), "undo": .boolean(true)], check: check)
    }
}
