import ChecklistTransport
import SwiftUI

struct OwnerApprovalView: View {
    let entry: InboxEntry
    let client: ChecklistClient
    let didSend: () -> Void
    @State private var approval: OwnerApproval?
    @State private var result: OwnerResult?
    @State private var handoff: PairingHandoff?
    @State private var showCode = false
    @State private var issue: String?
    @State private var busy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(entry.title).font(.title2)
            if let approval {
                approvalDetails(approval)
            } else if issue == nil { ProgressView("Loading approval…") }
            if let result {
                OwnerReceiptView(result: result, title: "Approval") { Task { await recover(result.id) } }
            }
            if let handoff {
                Text("Enter this approval ID and one-time code on the approved device.")
                LabeledContent("Approval ID", value: handoff.approvalID).textSelection(.enabled)
                Toggle("Show one-time pairing code", isOn: $showCode)
                if showCode {
                    LabeledContent("Pairing code", value: handoff.code).privacySensitive().textSelection(.enabled)
                }
            }
            if let issue { Text(issue).foregroundStyle(.secondary) }
        }
        .task {
            do { approval = try await .read(client, entry: entry) }
            catch { issue = ownerIssue(error) }
        }
        .onDisappear { showCode = false; handoff = nil }
    }

    @ViewBuilder private func approvalDetails(_ approval: OwnerApproval) -> some View {
        facts(approval.record, fields: ["purpose"])
        facts(approval.record["target"], fields: ["issuer_id", "fingerprint", "purpose", "generation"])
        let providers = approval.record["machine"]["providers"].array.compactMap(\.string)
        if !providers.isEmpty { Text(providers.joined(separator: ", ")) }
        ForEach(Array(approval.record["machine"]["workspaces"].array.enumerated()), id: \.offset) { _, grant in
            facts(grant, fields: ["id", "project_id", "root_ref", "root_fingerprint", "binding_scope", "permission"])
            let capabilities = grant["capabilities"].array.compactMap(\.string)
            if !capabilities.isEmpty { Text(capabilities.joined(separator: ", ")) }
        }
        if result == nil {
            Button("Approve this key and scope") { Task { await submit(approval) } }.disabled(busy)
        }
    }

    @MainActor private func submit(_ approval: OwnerApproval) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            (result, handoff) = try await approval.send(using: client, scope: client.currentScope())
            if case .committed = result { didSend() }
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func recover(_ id: String) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            result = try await OwnerResult.recover(id, project: nil, using: client, scope: client.currentScope())
            if case .committed = result { didSend() }
        } catch { issue = ownerIssue(error) }
    }
}
