import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct MediaRoundContext: View {
    let api: MediaClient
    let header: WatchValue
    let changed: () -> Void

    @State private var direction = ""
    @State private var reason = ""
    @State private var command: MediaCommand?
    @State private var issue: String?

    var body: some View {
        DisclosureGroup("Round context and direction") {
            TextField("Direction for this round", text: $direction, axis: .vertical)
            OwnerStepButton("Approve direction…", blocked: missingDirection, action: setupDirection)
            if !header["attention"].array.isEmpty { reconciliation }
            if let issue { MediaError(message: issue) }
        }
        .sheet(isPresented: Binding(get: { command != nil }, set: { if !$0 { command = nil } })) {
            if let command {
                MediaCommandDialog(api: api, command: command) { _ in self.command = nil; changed() }
            }
        }
    }

    private var missingDirection: String? {
        direction.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "Write the direction first." : nil
    }

    private var reconciliation: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(Array(header["attention_sources"].array.enumerated()), id: \.offset) { _, source in
                Text(source.text("body", "title") ?? "Changed context").textSelection(.enabled)
            }
            TextField("Reason for resolving the context change", text: $reason, axis: .vertical)
            OwnerStepHint(text: MediaDecisionStep.reason(reason))
            HStack {
                Button("Keep pinned…") { setupReconciliation(action: "keep") }
                Button("Apply changes…") { setupReconciliation(action: "migrate") }
            }.disabled(MediaDecisionStep.reason(reason) != nil)
        }
    }

    private func setupDirection() {
        guard let round = header["id"].string else { return }
        command = .init(title: "Approve round direction", method: "media_context_approve", subject: round,
                        fields: ["kind": .string("direction"), "round_id": .string(round),
                                 "body": .string(direction.trimmingCharacters(in: .whitespacesAndNewlines))])
    }

    private func setupReconciliation(action: String) {
        do {
            var fields = try MediaRoundFence(header: header).revision()
            fields["observed_context_token"] = .string(try header.requiredText("observed_context_token"))
            fields["attention_ids"] = .array(try header.requireArray("attention_ids"))
            fields["action"] = .string(action)
            fields["reason"] = .string(reason.trimmingCharacters(in: .whitespacesAndNewlines))
            command = .init(title: action == "keep" ? "Keep pinned context" : "Apply context changes",
                            method: "media_context_reconcile", subject: try header.requiredText("id"), fields: fields)
        } catch { issue = ownerIssue(error) }
    }
}
