import ChecklistTransport
import SwiftUI

public struct OwnerNoteView: View {
    let subject: NoteSubject
    let client: ChecklistClient
    let didSend: () -> Void
    let attachments: [OwnerNoteAttachment]
    @Environment(\.dismiss) private var dismiss
    @Environment(\.ownerNoteDeliveryChanged) private var deliveryChanged
    @State private var destination: OwnerNoteDestination?
    @State private var prior: [WatchValue] = []
    @State private var bodyText = ""
    @State private var route = "all"
    @State private var direction = false
    @State private var correction = ""
    @State private var retraction = false
    @State private var confirming = false
    @State private var busy = false
    @State private var issue: String?
    @State private var result: OwnerResult?
    @State private var mentions: OwnerNoteMentions?
    @State private var mentionChoices: [Int64: Int] = [:]
    @State private var pendingMentionID: String?

    public init(subject: NoteSubject, client: ChecklistClient, didSend: @escaping () -> Void) {
        self.init(subject: subject, client: client, attachments: [], didSend: didSend)
    }

    package init(subject: NoteSubject, client: ChecklistClient, attachments: [OwnerNoteAttachment],
                 didSend: @escaping () -> Void) {
        self.subject = subject
        self.attachments = attachments
        self.client = client
        self.didSend = didSend
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(subject.field == "task_id" ? "Add note" : "Add Triage note").font(.title2)
            if let destination {
                noteForm(destination)
            } else if issue == nil { ProgressView("Resolving recipients…") }
            if let pendingMentionID {
                OwnerReceiptView(result: .pending(pendingMentionID), title: "Mention preparation") {
                    Task { await resolveMentions(pending: pendingMentionID) }
                }
            }
            if let issue { Text(issue).foregroundStyle(.secondary) }
            if let result {
                OwnerReceiptView(result: result, title: "Note") { Task { await recover(result.id) } }
            }
            HStack {
                Button("Refresh recipients") { Task { await refresh() } }
                    .disabled(busy || result != nil || pendingMentionID != nil)
                Spacer()
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Review and send") { confirming = true }
                    .disabled(busy || result != nil || destination == nil ||
                              pendingMentionID != nil || (shouldPrepareMentions && mentions?.resolved != true) ||
                              bodyText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding()
        .frame(minWidth: 440, idealWidth: 530)
        .task { await refresh() }
        .onChange(of: Data(noteBody.utf8).ownerDigest) { _, _ in clearMentions() }
        .onChange(of: shouldPrepareMentions) { _, _ in clearMentions() }
        .confirmationDialog("Send this note?", isPresented: $confirming) {
            Button("Sign and send") { Task { await submit() } }
        } message: {
            if let destination { Text(recipientDescription(destination)) }
        }
    }

    private func noteForm(_ destination: OwnerNoteDestination) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            correctionPicker
            if correction.isEmpty {
                Toggle("Owner direction requiring action", isOn: $direction)
                    .onChange(of: direction) { _, _ in route = "all" }
                if !direction {
                    recipientPicker(destination)
                }
            } else {
                Toggle("Retract this note", isOn: $retraction)
            }
            TextField(retraction && !correction.isEmpty ? "Retraction reason" : "Note",
                      text: $bodyText, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(4...8)
            if shouldPrepareMentions { mentionControls }
            Text(recipientDescription(destination)).foregroundStyle(.secondary)
        }
        .disabled(busy || result != nil || pendingMentionID != nil)
    }

    @ViewBuilder private var correctionPicker: some View {
        if !prior.isEmpty {
            Picker("Note", selection: Binding(get: { correction.opaqueID }, set: { correction = $0.rawValue })) {
                Text("New note").tag("".opaqueID)
                correctionChoices
            }
        }
    }

    private var correctionChoices: some View {
        ForEach(prior.compactMap { $0["id"].string.opaqueID }, id: \.self) { id in
            let description = prior.first { $0["id"].string.opaqueID == id }?.text("body") ?? id.rawValue
            Text("Correct \(String(description.prefix(60)))").tag(id)
        }
    }

    private func recipientPicker(_ destination: OwnerNoteDestination) -> some View {
        Picker("Send to", selection: Binding(get: { route.opaqueID }, set: { route = $0.rawValue })) {
            Text("Current handlers").tag("all".opaqueID)
            if subject.field == "task_id" {
                Text("Holder").tag("holder".opaqueID)
                Text("Triage orchestrator").tag("orchestrator".opaqueID)
                ForEach(destination.recipients, id: \.identity) { recipient in
                    Text(recipient.name).tag(("session:" + recipient.id).opaqueID)
                }
            }
        }
    }

    private var companion: OwnerNoteCompanion? {
        guard correction.isEmpty, !attachments.isEmpty, !bodyText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return nil }
        return OwnerNoteCompanion(text: bodyText, attachments: attachments)
    }

    private var noteBody: String { companion?.body ?? bodyText }

    private var shouldPrepareMentions: Bool {
        subject.field == "task_id" && correction.isEmpty && !direction && route == "all" && noteBody.contains("@")
    }

    @ViewBuilder private var mentionControls: some View {
        if let mentions {
            ForEach(mentions.matches) { token in
                mentionChoice(token)
            }
        }
        if mentions?.resolved != true {
            Button("Resolve mentions") { Task { await resolveMentions() } }
                .disabled(!((mentions?.matches ?? []).allSatisfy { $0.selection(mentionChoices[$0.id]) != nil }))
        }
    }

    @ViewBuilder private func mentionChoice(_ token: OwnerNoteMentions.Mention) -> some View {
        if token.choices.isEmpty {
            Text("No match for \(token.title). Correct or escape the mention.")
        } else {
            Picker(token.title, selection: Binding(
                get: { mentionChoices[token.id] ?? -1 }, set: { mentionChoices[token.id] = $0 }
            )) {
                Text("Choose exact target…").tag(-1)
                ForEach(token.choices) { Text($0.title).tag($0.id) }
            }
        }
    }

    private func clearMentions() {
        mentions = nil
        mentionChoices = [:]
    }

    private func recipientDescription(_ destination: OwnerNoteDestination) -> String {
        let recipients = destination.recipients.filter { recipient in
            if direction || !correction.isEmpty || route == "all" { return true }
            if route.hasPrefix("session:") { return ("session:" + recipient.id).opaqueID == route.opaqueID }
            if route == "holder" { return ["holder", "handler", "registered_child"].contains(recipient.role) }
            return recipient.role == "triage_orchestrator"
        }
        var names = recipients.map { "\($0.name) · \(label($0.role))" }
        if shouldPrepareMentions, let mentions { names += mentions.resolvedNames.map { "Mention · " + $0 } }
        return names.isEmpty ? "Saved for pickup when a handler is available." : names.joined(separator: "\n")
    }

    @MainActor private func refresh() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            destination = try await .read(client, subject: subject)
            clearMentions()
            direction = false
            route = "all"
            correction = ""
            retraction = false
            guard subject.field == "task_id" else { return }
            let id = subject.id
            let history = try await client.ownerRead(["v1", "projects", id.project, "history"], project: id.project,
                                                     arguments: [.init(name: "task_id", value: id.id),
                                                                 .init(name: "limit", value: "40")])
            prior = history["messages"].array.filter {
                $0["project_id"].string.opaqueID == id.project.opaqueID && $0["task_id"].string.opaqueID == id.id.opaqueID &&
                    $0["origin"].string == "human_ui" && $0["kind"].string == "note" &&
                    $0["note_revision_state"].string != "retracted"
            }
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func submit() async {
        guard !busy, let destination else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            let exact = destination.recipients.first { ("session:" + $0.id).opaqueID == route.opaqueID }
            let newNote = correction.isEmpty
            let narrowed = newNote && !direction && ["holder", "orchestrator"].contains(route) ? route : nil
            let routing = OwnerNoteDestination.Routing(
                audience: narrowed, exact: newNote && !direction ? exact : nil,
                direction: newNote && direction, correction: newNote ? nil : correction,
                retraction: !newNote && retraction
            )
            let action = try destination.action(body: noteBody, routing: routing,
                                                mentions: shouldPrepareMentions ? mentions : nil, client: client, companion: companion)
            result = try await action.send(using: client, scope: client.currentScope())
            publishResult()
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func resolveMentions(pending: String? = nil) async {
        guard !busy, let destination else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            let scope = try await client.currentScope()
            let result: OwnerResult
            if let pending {
                result = try await OwnerResult.recover(pending, project: subject.id.project, using: client, scope: scope)
            } else {
                let selections = mentions?.matches.compactMap { $0.selection(mentionChoices[$0.id]) } ?? []
                let action = try destination.prepareMentions(body: noteBody, selections: selections, client: client)
                result = try await action.send(using: client, scope: scope)
            }
            switch result {
            case .pending(let id):
                pendingMentionID = id
            case .committed(_, let data):
                pendingMentionID = nil
                mentionChoices = [:]
                mentions = try OwnerNoteMentions(data, subject: subject, body: noteBody)
            }
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func recover(_ id: String) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            result = try await OwnerResult.recover(id, project: subject.id.project, using: client, scope: client.currentScope())
            publishResult()
        } catch { issue = ownerIssue(error) }
    }

    private func publishResult() {
        guard case let .committed(_, data) = result else { return }
        didSend()
        if let id = data["message_id"].string { deliveryChanged.send(subject, id) }
    }

}


package struct OwnerNoteDeliveryChanged {
    let send: (NoteSubject, String) -> Void
    package init(send: @escaping (NoteSubject, String) -> Void) { self.send = send }
}

package extension EnvironmentValues {
    @Entry var ownerNoteDeliveryChanged = OwnerNoteDeliveryChanged { _, _ in }
}
