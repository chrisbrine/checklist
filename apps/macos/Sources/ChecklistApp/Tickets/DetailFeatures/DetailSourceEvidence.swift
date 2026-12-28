import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct DetailSourceExecution: Sendable {
    package let ticket: WatchID
    package let execution: String

    package init(ticket: WatchID, execution: String) {
        self.ticket = ticket
        self.execution = execution
    }

    package func scoped(_ record: WatchValue) throws -> WatchValue {
        guard record["id"].string.opaqueID == execution.opaqueID,
              record["project_id"].string.opaqueID == ticket.project.opaqueID,
              record["task_id"].string.opaqueID == ticket.id.opaqueID else { throw WatchIssue.changed }
        return record
    }

    package func read(using client: ChecklistClient) async throws -> WatchValue? {
        guard !execution.isEmpty else { throw ClientError.invalidRequest }
        do {
            let record = try await client.ownerQuery("source_execution_get", project: ticket.project,
                                                     fields: ["execution_id": execution])
            return try scoped(record)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }
}

package struct DetailSourceInspector: View {
    let ticket: WatchID
    let client: ChecklistClient
    @Environment(\.dismiss) private var dismiss
    @State private var execution: String
    @State private var pending = false
    @State private var record: WatchValue?
    @State private var issue: String?

    package init(ticket: WatchID, execution: String = "", client: ChecklistClient) {
        self.ticket = ticket
        self.client = client
        _execution = State(initialValue: execution)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            heading("Source execution")
            HStack {
                TextField("Execution ID", text: $execution).textFieldStyle(.roundedBorder).disabled(pending)
                Button("Inspect", action: inspect).disabled(execution.isEmpty || pending)
            }
            if pending { ProgressView() }
            if let record {
                facts(record, fields: ["state", "kind", "started_at", "finished_at", "created_at", "result", "exit_code"])
                DisclosureGroup("Exact source and output") { sourceFacts(record) }.checklistFont(.caption)
            }
            if let issue { Text(issue).foregroundStyle(Color.checklistSecondaryText) }
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.page)
        .frame(minWidth: 490)
        .task { if !execution.isEmpty { await refresh() } }
        .onChange(of: execution) { _, _ in record = nil; issue = nil }
    }

    private func sourceFacts(_ record: WatchValue) -> some View {
        facts(record, fields: ["id", "revision", "attempt_id", "source_capture_id", "head_commit",
                               "tree_digest", "output_sha256"])
            .textSelection(.enabled)
    }

    private func inspect() { Task { await refresh() } }

    private func refresh() async {
        guard !pending else { return }
        pending = true
        defer { pending = false }
        record = nil
        issue = nil
        do {
            let target = DetailSourceExecution(ticket: ticket, execution: execution)
            let result = try await target.read(using: client)
            try Task.checkCancellation()
            guard execution.opaqueID == target.execution.opaqueID else { return }
            record = result
        } catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }
}
