import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct ArtifactSubmissionForm: View {
    let read: WorkReviewRead
    let enabled: Bool
    let submit: ([WorkArtifact]) -> Void
    @State private var selected: Set<WorkArtifact> = []

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Submit ticket evidence").checklistFont(.title)
            Text("Select managed files from this ticket to include in the submission.").checklistFont(.callout)
            WorkArtifactPicker(read: read, selection: $selected)
            WorkFormActions(title: "Submit evidence", enabled: enabled && !selected.isEmpty) {
                submit(orderedArtifacts(selected))
            }
        }
    }
}

struct WorkArtifactPicker: View {
    let read: WorkReviewRead
    @Binding var selection: Set<WorkArtifact>
    @State private var artifacts: [WorkArtifact] = []
    @State private var next: String?
    @State private var loading = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let error {
                Text(error).foregroundStyle(.secondary).checklistFont(.caption)
                Button("Retry attachments") { load(nil) }.disabled(loading)
            }
            if artifacts.isEmpty && !loading && error == nil {
                Text("No available managed files on this ticket.").checklistFont(.caption).foregroundStyle(.secondary)
            }
            if !artifacts.isEmpty { rows }
            paging
        }
        .task { await page(nil) }
    }

    private var paging: some View {
        HStack {
            Text("\(selection.count) selected").checklistFont(.caption).foregroundStyle(.secondary)
            Spacer()
            if let next { Button("More files") { load(next) }.disabled(loading) }
            if loading { ProgressView().controlSize(.small) }
        }
    }

    private var rows: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.small) {
                ForEach(artifacts) { artifact in
                    Toggle(artifact.name, isOn: binding(for: artifact)).toggleStyle(.checkbox)
                }
            }
            .padding(Spacing.compact)
        }
        .frame(maxHeight: 250)
    }

    private func binding(for artifact: WorkArtifact) -> Binding<Bool> {
        Binding { selection.contains(artifact) } set: { selected in
            if selected { selection.insert(artifact) }
            else { selection.remove(artifact) }
        }
    }

    private func load(_ cursor: String?) { Task { await page(cursor) } }

    private func page(_ cursor: String?) async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            let result = try await read.attachments(cursor: cursor)
            try Task.checkCancellation()
            let exact = result.rows.compactMap { WorkArtifact($0, for: read.ticket) }
            if cursor == nil { artifacts = []; selection = [] }
            var ids = Set(artifacts.map(\.id))
            artifacts += exact.filter { ids.insert($0.id).inserted }
            next = result.next
            error = nil
        } catch {
            if !Task.isCancelled { self.error = workIssue(error) }
        }
    }
}

func orderedArtifacts(_ artifacts: Set<WorkArtifact>) -> [WorkArtifact] {
    artifacts.sorted { $0.id.rawValue < $1.id.rawValue }
}

struct WorkRecoveryForm: View {
    let attempt: String
    let executions: [RecoveryExecution]
    let enabled: Bool
    let submit: (RecoveryObservation) -> Void
    @State private var reason = ""
    @State private var process = ""
    @State private var registry = ""
    @State private var files = ""
    @State private var confirmed = false
    @State private var observedExecutions: Set<OpaqueID> = []

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Recover stopped work").checklistFont(.title)
            Text("Verify that this handler’s actual native process and registry entry are both gone. Record where you inspected its reserved files.")
                .checklistFont(.callout)
            TextField("Reason for recovery", text: $reason)
            TextField("Native process observation", text: $process)
            TextField("Native registry observation", text: $registry)
            TextField("Reserved file observation", text: $files)
            Toggle("I verified the exact handler stopped", isOn: $confirmed).toggleStyle(.checkbox)
            ForEach(executions) { execution in
                Toggle("Verified \(execution.label) stopped", isOn: executionBinding(execution)).toggleStyle(.checkbox)
            }
            WorkFormActions(title: "Revoke stopped claim", enabled: ready) {
                submit(.init(attempt: attempt, reason: reason, process: process, registry: registry,
                             files: files, executions: executions))
            }
        }
        .textFieldStyle(.roundedBorder)
    }

    private var ready: Bool {
        enabled && confirmed && observedExecutions == Set(executions.map(\.id)) &&
            [reason, process, registry, files].allSatisfy { !$0.workText.isEmpty }
    }

    private func executionBinding(_ execution: RecoveryExecution) -> Binding<Bool> {
        Binding { observedExecutions.contains(execution.id) } set: { checked in
            if checked { observedExecutions.insert(execution.id) }
            else { observedExecutions.remove(execution.id) }
        }
    }
}
