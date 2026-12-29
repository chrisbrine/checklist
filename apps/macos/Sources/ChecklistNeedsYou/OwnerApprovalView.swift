import ChecklistOwner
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
    @State private var useRequestedCapabilities = false
    @State private var thisMac = false

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            Text(entry.title)
                .checklistFont(.title).accessibilityAddTraits(.isHeader)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            if let issue { OwnerIssueBanner(issue, retry: approval == nil ? reload : nil) }
            if let approval { approvalDetails(approval) }
            else if issue == nil { ProgressView("Loading approval…") }
            if busy { ProgressView("Working…") }
            if let result { receiptView(result) }
            if let handoff { pairingDetails(handoff) }
        }
        .task { await load() }
        .onDisappear { showCode = false; handoff = nil }
    }

    private func receiptView(_ result: OwnerResult) -> some View {
        OwnerReceiptView(result: result, title: "Approval") { Task { await recover(result.id) } }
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
            let purpose = approval.record["purpose"].string ?? ""
            if let machine = try? approval.approvalMachine(purpose: purpose, useRequestedCapabilities: useRequestedCapabilities) {
                if machine != .null { machineDetails(machine, approval: approval) }
                if result == nil { approveButton(approval) }
            } else { OwnerIssueBanner(ownerIssue(ClientError.invalidResponse)) }
        }
    }

    private func approveButton(_ approval: OwnerApproval) -> some View {
        Button(thisMac ? "Approve key and scope for this Mac" : "Approve this key and scope") { Task { await submit(approval) } }
            .buttonStyle(.borderedProminent)
            .tint(.checklistAccent)
            .disabled(busy)
    }

    private func machineDetails(_ machine: WatchValue, approval: OwnerApproval) -> some View {
        OwnerDetailSection(title: "Machine access") {
            if approval.canUseRequestedCapabilities && result == nil {
                Toggle("Use only the requested capabilities", isOn: $useRequestedCapabilities)
                    .disabled(busy)
            }
            if approval.canEnrollThisMac && result == nil { localEnrollmentChoice }
            machineAccess(machine)
        }
    }

    private var localEnrollmentChoice: some View {
        Toggle(isOn: $thisMac) {
            Text("This approval is for this Mac")
            if let name = Host.current().localizedName { Text(verbatim: name) }
        }
        .disabled(busy)
    }

    @ViewBuilder private func machineAccess(_ machine: WatchValue) -> some View {
        if let host = try? MachineHost(wire: machine["host"]) { LabeledContent("Computer", value: host.name) }
        let providers = machine["providers"].array.compactMap(\.string)
        if !providers.isEmpty { Text(providers.joined(separator: ", ")) }
        ForEach(Array(machine["workspaces"].array.enumerated()), id: \.offset) { _, grant in
            VStack(alignment: .leading, spacing: Spacing.small) {
                facts(grant, fields: ["id", "project_id", "root_ref", "root_fingerprint", "binding_scope", "permission"])
                let capabilities = grant["capabilities"].array.compactMap(\.string)
                Text(capabilities == AgentCapabilities.full ? "All agent capabilities" : capabilities.joined(separator: ", "))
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

    private func selectedLocalHost() throws -> MachineHost? {
        guard thisMac else { return nil }
        guard let name = Host.current().localizedName else { throw ClientError.invalidRequest }
        return try MachineHost(computer: PrivateFileStore.localComputerID(), name: name, platform: "macos")
    }

    @MainActor private func submit(_ approval: OwnerApproval) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            (result, handoff) = try await approval.send(using: client, scope: client.currentScope(),
                                                       useRequestedCapabilities: useRequestedCapabilities,
                                                       localHost: selectedLocalHost())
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
