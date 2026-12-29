import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct WorkReviewRequestForm: View {
    let read: WorkReviewRead
    let manifest: String
    let gate: String
    let prior: WorkReviewRequest?
    let enabled: Bool
    let submit: (ReviewRequestDraft) -> Void
    @State private var reviewer: OpaqueID?
    @State private var candidates: [WorkReviewer] = []
    @State private var next: String?
    @State private var loading = false
    @State private var error: String?
    @State private var reason = ""
    @State private var supplemental: Set<WorkArtifact> = []

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(prior == nil ? "Request review" : "Retry review").checklistFont(.title)
            LabeledContent("Gate", value: gate.workLabel)
            LabeledContent("Submission", value: manifest).textSelection(.enabled)
            reviewerPicker
            if prior != nil {
                TextField("Reason for retry", text: $reason, axis: .vertical).lineLimit(2...4).textFieldStyle(.roundedBorder)
            }
            if prior?.state == "evidence_requested" {
                Text("Supplemental managed evidence").checklistFont(.captionStrong)
                WorkArtifactPicker(read: read, selection: $supplemental)
            }
            WorkFormActions(title: "Request review", enabled: ready) {
                submit(.init(manifest: manifest, gate: gate, prior: prior, reason: reason,
                             reviewer: reviewer?.rawValue, supplemental: orderedArtifacts(supplemental)))
            }
        }
        .task { await reviewers(nil) }
    }

    private var reviewerPicker: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Picker("Proposed reviewer", selection: $reviewer) {
                Text("Any eligible reviewer").tag(Optional<OpaqueID>.none)
                ForEach(candidates) { choice in
                    Text(choice.name).tag(Optional(choice.id))
                }
            }
            Text("The service checks reviewer eligibility and contributor independence for the selected submission.")
                .foregroundStyle(.secondary).checklistFont(.caption)
            if let next { Button("More sessions") { loadReviewers(next) }.disabled(loading) }
            if let error { Text(error).foregroundStyle(.secondary).checklistFont(.caption) }
        }
    }

    private var ready: Bool { enabled && (prior == nil || !reason.workText.isEmpty) }

    private func loadReviewers(_ cursor: String) { Task { await reviewers(cursor) } }

    private func reviewers(_ cursor: String?) async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            let page = try await read.reviewerPage(cursor: cursor)
            try Task.checkCancellation()
            let loaded = page.rows.compactMap { WorkReviewer($0, ticket: read.ticket) }
            var ids = Set(cursor == nil ? [] : candidates.map(\.id))
            let fresh = loaded.filter { ids.insert($0.id).inserted }
            candidates = cursor == nil ? fresh : candidates + fresh
            next = page.next
            error = nil
        } catch { if !Task.isCancelled { self.error = workIssue(error) } }
    }
}
