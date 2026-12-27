import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import Foundation
import Observation
import SwiftUI

/// Native bottom note strip state machine conforming to `TicketStripPort`.
/// Guarantees: changed receiver stops send, lost reply retries the exact original intent/command ID
/// even if recipients change, and unsent drafts survive reload, connection drop, and restart via the durable vault.
@MainActor @Observable
package final class NoteStripController: TicketStripPort {
    let client: ChecklistClient
    let performer: any HandOutPerforming
    let onDidSend: @MainActor () -> Void

    package internal(set) var selection: TicketSelectionIntent?
    package internal(set) var subject: NoteSubject?
    package internal(set) var title = ""
    package internal(set) var key = ""
    package var draft = NoteStripDraft()
    package internal(set) var destination: NoteDestination?
    package internal(set) var pendingCommandID: String?
    package internal(set) var outcome = NoteStripOutcome.none
    package internal(set) var busy = false
    package internal(set) var recipientsChanged = false
    package internal(set) var resolvedMentionsSummary: String?
    package var confirming = false
    package internal(set) var focusToken = UUID()
    @ObservationIgnored var loadTask: Task<Void, Never>?
    @ObservationIgnored var loadGeneration = 0

    package init(
        client: ChecklistClient,
        performer: any HandOutPerforming = LiveHandOutPerformer(),
        onDidSend: @escaping @MainActor () -> Void = {}
    ) {
        self.client = client
        self.performer = performer
        self.onDidSend = onDidSend
    }

    package var canSend: Bool {
        !busy && subject != nil && destination != nil && !recipientsChanged && pendingCommandID == nil && draft.isValid
    }

    package var stripView: AnyView? {
        guard selection != nil || outcome != .none else { return nil }
        return AnyView(NoteStripView(controller: self, client: client, performer: performer))
    }

    package func select(_ selection: TicketSelectionIntent) {
        loadTask?.cancel()
        self.selection = selection
        let next = Self.subject(for: selection)
        subject = next
        recipientsChanged = false
        confirming = false
        resolvedMentionsSummary = nil
        loadTask = Task { [weak self] in
            guard !Task.isCancelled else { return }
            await self?.runLoad(subject: next)
        }
    }

    package func deselect() {
        loadTask?.cancel()
        if let current = subject, pendingCommandID == nil, !draft.body.isEmpty {
            let snapshot = draft
            Task { [client] in try? await snapshot.save(client, subject: current) }
        }
        selection = nil
        subject = nil
        destination = nil
        recipientsChanged = false
        confirming = false
        resolvedMentionsSummary = nil
    }

    package func focusNote(project: TicketID, target: TicketSelectionTarget) {
        let next = Self.subject(project: project, target: target)
        if subject != next {
            subject = next
            selection = TicketSelectionIntent(project: project, target: target, revision: TicketID("0"))
            loadTask?.cancel()
            loadTask = Task { [weak self] in
                guard !Task.isCancelled else { return }
                await self?.runLoad(subject: next)
            }
        }
        focusToken = UUID()
    }

    package func updateBody(_ text: String) {
        draft.body = text
        confirming = false
        if draft.activeMentionTarget == nil {
            draft.mentionTarget = nil
            draft.mentionBodyDigest = nil
            resolvedMentionsSummary = nil
        }
        saveDraftAsync()
    }

    package func updateRouting(_ routing: NoteStripRouting) {
        draft.routing = routing
        confirming = false
        if routing.requiresConfirmation {
            draft.mentionTarget = nil
            draft.mentionBodyDigest = nil
            resolvedMentionsSummary = nil
        }
        saveDraftAsync()
    }

    package func updateAttachments(_ items: [NoteAttachmentItem]) {
        draft.attachments = Array(items.prefix(NoteAttachmentItem.maxPerNote))
        if draft.activeMentionTarget == nil {
            draft.mentionTarget = nil
            draft.mentionBodyDigest = nil
            resolvedMentionsSummary = nil
        }
        saveDraftAsync()
    }

    package func confirmCurrentRecipients() {
        guard let destination else { return }
        draft.destinationToken = destination.token
        recipientsChanged = false
        if case .refused = outcome { outcome = .none }
    }

    private func saveDraftAsync() {
        guard let subject, pendingCommandID == nil else { return }
        let snapshot = draft
        Task { [client] in try? await snapshot.save(client, subject: subject) }
    }
}
