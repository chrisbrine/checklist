import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct OwnerApprovalView: View {
    @Environment(\.ownerInboxReadNamespace) private var readNamespace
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
        VStack(alignment: .leading, spacing: Spacing.section) {
            Text(entry.title)
                .checklistFont(.title).accessibilityAddTraits(.isHeader)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            if let issue { OwnerIssueBanner(issue, retry: approval == nil ? reload : nil) }
            if let approval { approvalDetails(approval) }
            else if issue == nil { ProgressView("Loading approval…") }
            if busy { ProgressView("Working…") }
            if let result {
                OwnerReceiptView(result: result, title: "Approval") { Task { await recover(result.id) } }
            }
            if let handoff { pairingDetails(handoff) }
        }
        .task { await load() }
        .onDisappear { showCode = false; handoff = nil }
    }

    private var reload: () -> Void { { Task { await load() } } }

    @MainActor private func load() async {
        do {
            issue = nil
            approval = try await OwnerReadNamespace.$current.withValue(readNamespace) {
                try await OwnerApproval.read(client, entry: entry)
            }
        } catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }

    private func approvalDetails(_ approval: OwnerApproval) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            OwnerDetailSection(title: "Key and purpose") {
                facts(approval.record, fields: ["purpose"])
                facts(approval.record["target"], fields: ["issuer_id", "fingerprint", "purpose", "generation"])
            }
            if approval.record["machine"] != .null { machineDetails(approval) }
            if result == nil { approveButton(approval) }
        }
    }

    private func approveButton(_ approval: OwnerApproval) -> some View {
        Button("Approve this key and scope") { Task { await submit(approval) } }
            .buttonStyle(.borderedProminent)
            .tint(.checklistAccent)
            .disabled(busy)
    }

    private func machineDetails(_ approval: OwnerApproval) -> some View {
        OwnerDetailSection(title: "Machine access") { machineAccess(approval) }
    }

    @ViewBuilder private func machineAccess(_ approval: OwnerApproval) -> some View {
        let machine = approval.record["machine"]
        let providers = machine["providers"].array.compactMap(\.string)
        if !providers.isEmpty { Text(providers.joined(separator: ", ")) }
        ForEach(Array(machine["workspaces"].array.enumerated()), id: \.offset) { _, grant in
            VStack(alignment: .leading, spacing: Spacing.small) {
                facts(grant, fields: ["id", "project_id", "root_ref", "root_fingerprint", "binding_scope", "permission"])
                let capabilities = grant["capabilities"].array.compactMap(\.string)
                if !capabilities.isEmpty { Text(capabilities.joined(separator: ", ")) }
            }
            .checklistCard(padding: Spacing.control)
        }
    }

    private func pairingDetails(_ handoff: PairingHandoff) -> some View {
        OwnerDetailSection(title: "Pair the approved device") {
            Text("Enter this approval ID and one-time code on the approved device.")
            LabeledContent("Approval ID", value: handoff.approvalID).textSelection(.enabled)
            Toggle("Show one-time pairing code", isOn: $showCode)
            if showCode {
                LabeledContent("Pairing code", value: handoff.code).privacySensitive().textSelection(.enabled)
            }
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
