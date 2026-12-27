import ChecklistOverview
import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct T3TicketActions: View {
    let ticket: T3Ticket
    let client: ChecklistClient?
    let connected: Bool
    let refresh: () -> Void

    package init(ticket: T3Ticket, client: ChecklistClient?, connected: Bool, refresh: @escaping () -> Void) {
        (self.ticket, self.client, self.connected, self.refresh) = (ticket, client, connected, refresh)
    }

    @State private var preview: T3Ticket?
    @State private var pending: String?
    @State private var busy = false
    @State private var issue: String?
    @State private var started = false

    package var body: some View {
        if let client, connected {
            VStack(alignment: .leading, spacing: 8) {
                startControls(client)
                pendingResult(client)
                if let message = issue ?? ticket.reason { Text(message).foregroundStyle(.secondary) }
                if started { Text("T3 started the thread. Session attachment is separate.").foregroundStyle(.secondary) }
            }
            .task(id: ticket.id) { await restore(client) }
            .sheet(isPresented: Binding(get: { preview != nil }, set: { if !$0 { preview = nil } })) {
                startSheet(client)
            }
        }
    }

    @ViewBuilder
    private func startSheet(_ client: ChecklistClient) -> some View {
        if let preview, let binding = preview.binding {
            VStack(alignment: .leading, spacing: 12) {
                Text("Start in T3").font(.title2)
                LabeledContent("Computer", value: binding.machineLabel ?? binding.expected.machine)
                LabeledContent("T3 project", value: binding.projectLabel ?? binding.expected.project)
                LabeledContent("Environment", value: binding.expected.environment)
                LabeledContent("Verified workspace", value: binding.values["workspace_identity"] ?? "")
                LabeledContent("Provider", value: binding.values["provider"] ?? "")
                LabeledContent("Provider instance", value: binding.values["provider_instance_id"] ?? "")
                LabeledContent("Model", value: binding.values["model"] ?? "")
                startButtons(preview, client: client)
            }
            .textSelection(.enabled)
            .padding()
            .frame(minWidth: 420, idealWidth: 520)
        }
    }

    private func startControls(_ client: ChecklistClient) -> some View {
        HStack {
            if ticket.binding != nil {
                Button("Start in T3") { Task { await inspect(client) } }
                    .disabled(busy || pending != nil)
            }
            if let thread = ticket.thread {
                Link("Open in T3", destination: thread)
            } else if let site = ticket.site {
                Link("Open T3 site", destination: site)
            }
        }
    }

    @ViewBuilder
    private func pendingResult(_ client: ChecklistClient) -> some View {
        if let pending {
            Button("Check T3 start result") { Task { await recover(pending, client: client) } }.disabled(busy)
        }
    }

    private func startButtons(_ preview: T3Ticket, client: ChecklistClient) -> some View {
        HStack {
            Spacer()
            Button("Cancel") { self.preview = nil }.keyboardShortcut(.cancelAction)
            Button("Sign and start") {
                self.preview = nil
                Task { await start(preview, client: client) }
            }
        }
    }

    private var draft: DraftScope { T3Ticket.draft(for: ticket.id) }

    private func restore(_ client: ChecklistClient) async {
        do { pending = try await client.featureCommand(for: draft)?.id }
        catch { issue = agentActionIssue(error) }
    }

    private func inspect(_ client: ChecklistClient) async {
        guard !busy, pending == nil else { return }
        busy = true
        defer { busy = false }
        issue = nil
        started = false
        do {
            pending = try await client.featureCommand(for: draft)?.id
            guard pending == nil else { return }
            let fresh = try await AgentTicket.read(ticket.id, using: client)
            let preview = T3Ticket(id: ticket.id, ticket: fresh)
            if preview.binding != nil { self.preview = preview }
            else { issue = preview.reason ?? "The ticket or T3 binding changed. Refresh the ticket." }
        } catch { issue = agentActionIssue(error) }
    }

    private func start(_ preview: T3Ticket, client: ChecklistClient) async {
        guard let expected = preview.binding?.expected, !busy, pending == nil else { return }
        busy = true
        defer { busy = false }
        do {
            let decision = try preview.action(using: client)
            let feature = CommandFeature(scope: draft, content: try JSONEncoder().encode(expected))
            let result = try await decision.send(using: client, scope: client.currentScope(), feature: feature)
            try await show(result, expected: expected, client: client)
        } catch { issue = agentActionIssue(error); refresh() }
    }

    private func recover(_ id: String, client: ChecklistClient) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        issue = nil
        do {
            guard let command = try await client.featureCommand(for: draft), command.id.opaqueID == id.opaqueID,
                  let content = command.content else { throw ClientError.stale }
            let expected = try JSONDecoder().decode(T3ExpectedStart.self, from: content)
            let result = try await OwnerResult.recoverFeature(id, target: draft, using: client)
            try await show(result, expected: expected, client: client)
        } catch {
            issue = agentActionIssue(error)
            if (try? await client.featureCommand(for: draft)?.id) == nil,
               case ClientError.refused = error { pending = nil; refresh() }
        }
    }

    private func show(_ result: OwnerResult, expected: T3ExpectedStart, client: ChecklistClient) async throws {
        pending = result.id
        guard case .committed(let id, let data) = result else {
            issue = "T3 start is pending. Check the original result."
            return
        }
        guard expected.startedThread(data) != nil else {
            issue = "T3 start outcome is unknown. The result did not verify the thread."
            return
        }
        try await client.retireFeature(draft, commandID: id)
        pending = nil
        issue = nil
        started = true
        refresh()
    }
}

package func agentActionIssue(_ error: any Error) -> String {
    switch error {
    case WatchIssue.changed:
        "The destination changed. Select it again before signing."
    case ClientError.refused(_, let code):
        code.map { "Request refused · \($0)" } ?? "Request refused."
    default:
        ownerIssue(error)
    }
}
