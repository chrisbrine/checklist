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
    package internal(set) var draftSaveIssue: String?
    package internal(set) var busy = false
    package internal(set) var recipientsChanged = false
    package internal(set) var resolvedMentionsSummary: String?
    package var confirming = false
    package internal(set) var focusToken = UUID()
    @ObservationIgnored let saveDebounce: Duration
    @ObservationIgnored var loadTask: Task<Void, Never>?
    @ObservationIgnored var loadGeneration = 0
    @ObservationIgnored var draftWriteGeneration = 0
    @ObservationIgnored var pendingDraftSave: (subject: NoteSubject, draft: NoteStripDraft, generation: Int)?
    @ObservationIgnored var draftDebounceTask: Task<Void, Never>?
    @ObservationIgnored var draftWriteTask: Task<Void, Never>?

    package init(
        client: ChecklistClient,
        performer: any HandOutPerforming = LiveHandOutPerformer(),
        saveDebounce: Duration = .milliseconds(250),
        onDidSend: @escaping @MainActor () -> Void = {}
    ) {
        self.client = client
        self.performer = performer
        self.saveDebounce = saveDebounce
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
        flushCurrentDraftOnLeave()
        loadTask?.cancel()
        self.selection = selection
        let next = Self.subject(for: selection)
        subject = next
        recipientsChanged = false
        confirming = false
        resolvedMentionsSummary = nil
        draftSaveIssue = nil
        loadTask = Task { [weak self] in
            guard !Task.isCancelled else { return }
            await self?.runLoad(subject: next)
        }
    }

    package func deselect() {
        loadTask?.cancel()
        flushCurrentDraftOnLeave()
        selection = nil
        subject = nil
        destination = nil
        recipientsChanged = false
        confirming = false
        resolvedMentionsSummary = nil
        draftSaveIssue = nil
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

    private func flushCurrentDraftOnLeave() {
        draftDebounceTask?.cancel()
        draftDebounceTask = nil
        if let current = subject, pendingCommandID == nil,
           pendingDraftSave != nil || !draft.body.isEmpty {
            draftWriteGeneration += 1
            pendingDraftSave = (current, draft, draftWriteGeneration)
            startDraftWriteLoop()
        }
    }

    private func saveDraftAsync() {
        guard let subject, pendingCommandID == nil else { return }
        draftWriteGeneration += 1
        pendingDraftSave = (subject, draft, draftWriteGeneration)
        draftDebounceTask?.cancel()
        if saveDebounce == .zero {
            draftDebounceTask = nil
            startDraftWriteLoop()
            return
        }
        let delay = saveDebounce
        draftDebounceTask = Task { [weak self] in
            do { try await Task.sleep(for: delay) } catch { return }
            self?.draftDebounceTask = nil
            self?.startDraftWriteLoop()
        }
    }

    package func flushDraftSaves() async {
        draftDebounceTask?.cancel()
        draftDebounceTask = nil
        if pendingDraftSave != nil { startDraftWriteLoop() }
        while let task = draftWriteTask { await task.value }
    }

    package func persistDraft() async throws {
        guard let subject, pendingCommandID == nil else { return }
        draftDebounceTask?.cancel()
        draftDebounceTask = nil
        if pendingDraftSave?.subject == subject { pendingDraftSave = nil }
        while let task = draftWriteTask { await task.value }
        do {
            try await draft.save(client, subject: subject)
            draftSaveIssue = nil
        } catch {
            draftSaveIssue = ownerIssue(error)
            throw error
        }
    }

    func startDraftWriteLoop() {
        guard draftWriteTask == nil, pendingDraftSave != nil else { return }
        draftWriteTask = Task { await self.drainPendingDraftSaves() }
    }

    private func drainPendingDraftSaves() async {
        defer { draftWriteTask = nil }
        while let job = pendingDraftSave {
            pendingDraftSave = nil
            do {
                try await job.draft.save(client, subject: job.subject)
                if subject == job.subject && draftWriteGeneration == job.generation {
                    draftSaveIssue = nil
                }
            } catch {
                if subject == job.subject && draftWriteGeneration == job.generation {
                    draftSaveIssue = ownerIssue(error)
                }
            }
        }
    }
}
