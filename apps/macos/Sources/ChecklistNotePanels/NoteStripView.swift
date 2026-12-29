import ChecklistDetailFeatures
import ChecklistOwner
import ChecklistStyle
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

/// Native bottom note strip view hosted beneath the shared ticket page.
/// Title takes automatic neutral focus; key copy, Send, and Check receipt are guarded `CommitButton`s.
package struct NoteStripView: View {
    @Bindable private var controller: NoteStripController
    private let client: ChecklistClient
    private let performer: any HandOutPerforming
    @State private var gate = StripGuard()
    @State private var showingPicker = false
    @State private var pickerSelection: [DetailManagedAttachment] = []
    @FocusState private var fieldFocused: Bool

    package init(controller: NoteStripController, client: ChecklistClient, performer: any HandOutPerforming) {
        self.controller = controller
        self.client = client
        self.performer = performer
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Divider()
            outcomeBanner
            if controller.selection != nil {
                headerRow
                composerRow
                recipientRow
            }
        }
        .padding(.horizontal, Spacing.section)
        .padding(.vertical, Spacing.control)
        .background(.background)
        .background(StripSurface(gate: gate))
        .environment(\.commitEntry, .page)
        .environment(\.commitGuard, gate)
        .onAppear { gate.current = { true }; gate.rest() }
        .onDisappear { controller.flushOnDisappear() }
        .onChange(of: controller.focusToken) { _, _ in fieldFocused = true }
        .onChange(of: fieldFocused) { _, _ in gate.reset() }
        .sheet(isPresented: $showingPicker, onDismiss: syncPickedAttachments) { attachmentPickerSheet }
    }

    private var headerRow: some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.small) {
            HostButton(gate: gate, key: "title", title: controller.title.isEmpty ? "Selected record" : controller.title,
                       help: controller.key)
            if !controller.key.isEmpty {
                CommitButton(controller.key, key: "copy-key", entry: .page, style: (false, false, true)) {
                    performer.copyText(controller.key)
                }
            }
            Spacer(minLength: 0)
        }
    }

    private var composerRow: some View {
        HStack(alignment: .bottom, spacing: Spacing.small) {
            TextField(
                "Write a note…",
                text: Binding(get: { controller.draft.body }, set: { controller.updateBody($0) }),
                axis: .vertical
            )
            .textFieldStyle(.roundedBorder)
            .lineLimit(1...6)
            .focused($fieldFocused)
            .disabled(controller.busy || controller.pendingCommandID != nil)
            if fieldFocused {
                Button("Focus Send") { fieldFocused = false; gate.focus("send") }
                    .keyboardShortcut(.return, modifiers: .command)
                    .buttonStyle(.link)
            }
            actionButton
        }
    }

    @ViewBuilder
    private var actionButton: some View {
        if controller.pendingCommandID != nil {
            CommitButton("Check receipt", key: "check-receipt", entry: .page, style: (true, false, !controller.busy)) {
                Task { await controller.checkReceipt() }
            }
        } else if controller.draft.requiresConfirmation && !controller.confirming {
            Button("Review…") { controller.confirming = true }
                .disabled(!controller.canSend)
        } else {
            let label = controller.confirming ? "Sign and send" : "Send"
            CommitButton(label, key: "send", entry: .page, style: (true, false, controller.canSend)) {
                Task { await controller.send() }
            }
        }
    }

    private var recipientRow: some View {
        HStack(spacing: Spacing.small) {
            recipientMenu
            if case .ticket = controller.subject {
                Button(controller.draft.attachments.isEmpty ? "Files" : "Files (\(controller.draft.attachments.count))") {
                    showingPicker = true
                }
                .buttonStyle(.link)
                .disabled(controller.busy || controller.pendingCommandID != nil)
                mentionControl
            }
            if controller.recipientsChanged {
                Button("Confirm current recipients") { controller.confirmCurrentRecipients() }
                    .buttonStyle(.link)
            }
            Spacer(minLength: 0)
        }
        .checklistFont(.caption)
    }

    private var recipientMenu: some View {
        let label = controller.destination?.summary(for: controller.draft.routing) ?? "Checking recipients…"
        return Menu(label) {
            Button("Current handlers") { controller.updateRouting(NoteStripRouting()) }
            if case .ticket = controller.subject { ticketRouteChoices }
            Divider()
            Button("Refresh recipients") { Task { await controller.refreshDestination() } }
        }
        .menuStyle(.borderlessButton)
        .disabled(controller.busy || controller.pendingCommandID != nil)
    }

    private var canResolveMentions: Bool {
        controller.pendingCommandID == nil
            && !controller.draft.routing.requiresConfirmation
            && controller.draft.body.contains("@")
    }

    @ViewBuilder
    private var mentionControl: some View {
        if canResolveMentions && controller.draft.activeMentionTarget != nil {
            Text("Mentions resolved").foregroundStyle(Color.checklistSecondaryText)
        } else if canResolveMentions {
            Button("Resolve mentions") { Task { await controller.resolveMentions() } }
                .buttonStyle(.link)
                .disabled(controller.busy || controller.destination == nil)
        }
    }

    @ViewBuilder
    private var ticketRouteChoices: some View {
        Button("Holder only") { controller.updateRouting(NoteStripRouting(audience: "holder")) }
        Button("Triage orchestrator") { controller.updateRouting(NoteStripRouting(audience: "orchestrator")) }
        Button("Owner direction requiring action") { controller.updateRouting(NoteStripRouting(direction: true)) }
        ForEach(controller.destination?.recipients ?? []) { recipient in
            Button("Only \(TicketPanelText.plain(recipient.display))") {
                controller.updateRouting(NoteStripRouting(exactSessionID: recipient.sessionID))
            }
        }
    }

    @ViewBuilder
    private var outcomeBanner: some View {
        if let issue = controller.draftSaveIssue {
            Text(verbatim: "Draft not saved. \(issue)").checklistFont(.caption).foregroundStyle(.orange)
        }
        switch controller.outcome {
        case .none:
            EmptyView()
        case .saved(let message, _):
            Text(verbatim: message).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        case .uncertain:
            Text("It is not certain that this change arrived.").checklistFont(.caption)
        case .refused(let reason):
            Text(verbatim: reason).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        }
    }

    @ViewBuilder
    private var attachmentPickerSheet: some View {
        if case .ticket(let ticket) = controller.subject {
            DetailManagedAttachmentPicker(ticket: ticket, client: client, selected: $pickerSelection)
        }
    }

    private func syncPickedAttachments() {
        let mapped = pickerSelection.map { item in
            NoteAttachmentItem(attachmentID: item.attachmentID, name: item.title, digest: item.digest, kind: item.kind)
        }
        controller.updateAttachments(mapped)
    }
}
