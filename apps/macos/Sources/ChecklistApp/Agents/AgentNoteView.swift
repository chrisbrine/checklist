import ChecklistOverview
import ChecklistTransport
import SwiftUI

struct AgentNoteView: View {
    let client: ChecklistClient
    let recipient: AgentSession
    let projects: [WatchRow]
    let prefill: WatchID?
    let initialProject: String?
    let groups: [AgentMessageGroup]
    let didSend: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var project: String?
    @State private var ticket: WatchID?
    @State private var bodyText = ""
    @State private var destination: AgentNoteDestination?
    @State private var busy = false
    @State private var confirm = false
    @State private var issue: String?
    @State private var pending: String?
    @State private var delivered: (evidence: [AgentDeliveryEvidence], savedForPickup: Bool)?

    private var target: AgentNoteTarget? {
        guard let project, projects.contains(where: { $0.id.project.opaqueID == project.opaqueID }) else { return nil }
        return AgentNoteTarget(session: recipient.id, project: project, ticket: ticket)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Send note to \(recipient.label)").font(.title2)
            VStack(alignment: .leading, spacing: 8) {
                projectPicker
                ticketPicker
            }
            .disabled(busy || pending != nil || delivered != nil)
            TextField("Note", text: $bodyText, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(4...8)
                .disabled(busy || pending != nil || delivered != nil)
            if let issue { Text(issue).foregroundStyle(.secondary) }
            if let delivered {
                if delivered.savedForPickup { Text("Note saved for pickup") }
                if delivered.evidence.isEmpty { Text("Delivery evidence unavailable") }
                ForEach(Array(delivered.evidence.enumerated()), id: \.offset) { _, evidence in AgentDeliveryStatus(evidence) }
            }
            buttons
        }
        .padding()
        .frame(minWidth: 440, idealWidth: 520)
        .interactiveDismissDisabled(busy)
        .task {
            project = prefill?.project ?? initialProject
            ticket = prefill
            if target != nil { await selectDestination() }
        }
        .confirmationDialog("Send this note?", isPresented: $confirm) {
            Button("Sign and send") { Task { await send() } }
        } message: {
            Text(recipient.label + (ticket == nil ? " · No ticket" : " · Linked to ticket"))
        }
    }

    private var projectPicker: some View {
        Picker("Project", selection: Binding(get: { project.opaqueID }, set: { value in
            project = value?.rawValue
            ticket = nil
            destination = nil
            issue = nil
        })) {
            Text("Choose project").tag(nil as OpaqueID?)
            ForEach(projects) { item in Text(item.title).tag(Optional(item.id.project.opaqueID)) }
        }
    }

    private var ticketPicker: some View {
        Picker("Ticket", selection: Binding(get: { ticket }, set: { value in
            ticket = value
            destination = nil
            issue = nil
        })) {
            Text("No ticket").tag(nil as WatchID?)
            ForEach(groups.filter { $0.id.projectID == project.opaqueID && $0.id.ticket != nil && $0.writable }) { group in
                Text(group.title).tag(group.id.ticket)
            }
            if let ticket, !groups.contains(where: { $0.id.ticket == ticket && $0.writable }) {
                Text("Selected ticket").tag(Optional(ticket))
            }
        }
        .disabled(project == nil)
    }

    @ViewBuilder
    private var leadingActionButton: some View {
        if let pending {
            Button("Check original result") { Task { await recover(pending) } }.disabled(busy)
        } else if delivered == nil {
            Button("Select destination") { Task { await selectDestination() } }
                .disabled(target == nil || busy)
        }
    }

    private var buttons: some View {
        HStack {
            leadingActionButton
            Spacer()
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction).disabled(busy)
            Button("Review and send") { confirm = true }
                .disabled(destination == nil || destination?.target != target || busy || delivered != nil || pending != nil ||
                          bodyText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }

    private func selectDestination() async {
        guard let target, !busy else { return }
        busy = true
        defer { busy = false }
        issue = nil
        destination = nil
        do {
            if bodyText.isEmpty, let saved = try await client.draft(for: target.draft) {
                bodyText = String(decoding: saved, as: UTF8.self)
            }
            if let command = try await client.featureCommand(for: target.draft) {
                pending = command.id
                issue = "The original result is pending."
                return
            }
            destination = try await AgentNoteDestination.read(client, target: target)
        } catch { issue = agentActionIssue(error) }
    }

    private func send() async {
        guard let destination, destination.target == target, !busy, pending == nil else { return }
        busy = true
        defer { busy = false }
        issue = nil
        let draft = destination.target.draft
        do {
            let action = try destination.action(body: bodyText, using: client)
            try await client.saveDraft(Data(bodyText.utf8), target: draft)
            let result = try await action.send(using: client, scope: client.currentScope(),
                                               feature: CommandFeature(scope: draft))
            try await show(result, draft: draft)
        } catch {
            issue = agentActionIssue(error)
            self.destination = nil
        }
    }

    private func recover(_ id: String) async {
        guard let target, !busy else { return }
        busy = true
        defer { busy = false }
        issue = nil
        do {
            let result = try await OwnerResult.recoverFeature(id, target: target.draft, using: client)
            try await show(result, draft: target.draft)
        } catch {
            issue = agentActionIssue(error)
            if (try? await client.featureCommand(for: target.draft)?.id) == nil,
               case ClientError.refused = error { pending = nil; destination = nil }
        }
    }

    private func show(_ result: OwnerResult, draft: DraftScope) async throws {
        pending = result.id
        guard case .committed(let id, let data) = result else {
            issue = "The original result is pending."
            return
        }
        try await client.retireFeature(draft, commandID: id, removeDraft: true)
        pending = nil
        delivered = (AgentNoteDestination.evidence(data, session: recipient.id),
                     data["delivery_status"].string == "saved_for_pickup")
        didSend()
    }
}
