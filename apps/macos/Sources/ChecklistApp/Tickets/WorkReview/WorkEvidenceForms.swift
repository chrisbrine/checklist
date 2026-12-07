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
    let attempt: WorkAttemptTarget
    let enabled: Bool
    let submit: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Check stopped work").checklistFont(.title)
            LabeledContent("Attempt", value: attempt.id.rawValue).textSelection(.enabled)
            Text("The service checks whether the host proved that the native process and registry entry are both gone. The host verifies closure and releases the claim when related work allows it.")
                .checklistFont(.callout)
            WorkFormActions(title: "Check closure", enabled: enabled, apply: submit)
        }
    }
}
