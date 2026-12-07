import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct ConversationReadinessView: View {
    let address: ConversationAddress
    let provider: String
    let client: ChecklistClient
    let selected: @MainActor () -> Bool

    @State private var expanded = false
    @State private var loading = false
    @State private var status: ConversationReadiness?
    @State private var issue: String?

    var body: some View {
        DisclosureGroup("Delivery readiness", isExpanded: $expanded) {
            if let status {
                Text(status.missing.detail)
                if let level = status.proof { LabeledContent("Proof level", value: display(level)) }
                if let prior = status.observation { observation(prior) }
            }
            if let issue { Text(issue).foregroundStyle(.secondary) }
            if loading { ProgressView().controlSize(.small) }
            Button("Refresh readiness") { Task { await read() } }.disabled(loading)
        }
        .checklistFont(.caption)
        .task(id: expanded) { if expanded { await read() } }
    }

    private func observation(_ value: ConversationReadiness.Observation) -> some View {
        DisclosureGroup("Last host observation") {
            LabeledContent("Status", value: display(value.status))
            LabeledContent("Observed", value: value.observedAt.formatted(date: .abbreviated, time: .standard))
            LabeledContent("Message", value: value.message)
            LabeledContent("Delivery", value: value.delivery)
        }
        .textSelection(.enabled)
    }

    private func display(_ value: String) -> String { value.replacingOccurrences(of: "_", with: " ").capitalized }

    private func read() async {
        guard expanded, selected(), !loading else { return }
        loading = true
        status = nil
        issue = nil
        defer { loading = false }
        do {
            let value = try await ConversationReadiness.read(address, provider: provider, using: client)
            if expanded, selected(), !Task.isCancelled { status = value }
        } catch {
            if expanded, selected(), !Task.isCancelled { issue = ownerIssue(error) }
        }
    }
}
