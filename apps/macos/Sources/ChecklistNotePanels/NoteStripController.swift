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
    @ObservationIgnored var hydratedSubject: NoteSubject?
    @ObservationIgnored var draftWriteGeneration = 0
    @ObservationIgnored var pendingDraftSaves: [NoteSubject: (draft: NoteStripDraft, generation: Int)] = [:]
    @ObservationIgnored var pendingDraftOrder: [NoteSubject] = []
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
        switchSubject(to: Self.subject(for: selection), selection: selection)
    }

    package func deselect() {
        flushCurrentDraftOnLeave()
        loadTask?.cancel()
        loadTask = nil
        loadGeneration += 1
        hydratedSubject = nil
        selection = nil
        subject = nil
        clearTransientState()
    }

    package func didClose() {
        flushCurrentDraftOnLeave()
        loadTask?.cancel()
        loadTask = nil
        loadGeneration += 1
    }

    package func flushOnDisappear() {
        flushCurrentDraftOnLeave()
    }

    package func focusNote(project: TicketID, target: TicketSelectionTarget) {
        let next = Self.subject(project: project, target: target)
        if subject != next {
            switchSubject(to: next, selection: TicketSelectionIntent(project: project, target: target, revision: TicketID("0")))
        }
        focusToken = UUID()
    }

    private func switchSubject(to next: NoteSubject, selection: TicketSelectionIntent) {
        flushCurrentDraftOnLeave()
        loadTask?.cancel()
        loadGeneration += 1
        hydratedSubject = nil
        self.selection = selection
        subject = next
        clearTransientState()
        loadTask = Task { [weak self] in
            guard !Task.isCancelled else { return }
            await self?.runLoad(subject: next)
        }
    }

    private func clearTransientState() {
        draft = NoteStripDraft()
        destination = nil
        pendingCommandID = nil
        recipientsChanged = false
        confirming = false
        resolvedMentionsSummary = nil
        draftSaveIssue = nil
        if case .uncertain = outcome { outcome = .none }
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

    private func enqueuePendingSave(subject: NoteSubject, draft: NoteStripDraft) {
        draftWriteGeneration += 1
        if pendingDraftSaves[subject] == nil { pendingDraftOrder.append(subject) }
        pendingDraftSaves[subject] = (draft, draftWriteGeneration)
    }

    func removePendingSave(for subject: NoteSubject) {
        pendingDraftSaves[subject] = nil
        pendingDraftOrder.removeAll { $0 == subject }
    }

    private func flushCurrentDraftOnLeave() {
        draftDebounceTask?.cancel()
        draftDebounceTask = nil
        if let current = subject, hydratedSubject == current, pendingCommandID == nil,
           pendingDraftSaves[current] != nil || !draft.body.isEmpty {
            enqueuePendingSave(subject: current, draft: draft)
        }
        if !pendingDraftOrder.isEmpty { startDraftWriteLoop() }
    }

    private func saveDraftAsync() {
        guard let subject, pendingCommandID == nil else { return }
        hydratedSubject = subject
        enqueuePendingSave(subject: subject, draft: draft)
        draftDebounceTask?.cancel()
        if saveDebounce == .zero {
            draftDebounceTask = nil
            startDraftWriteLoop()
            return
        }
        let delay = saveDebounce
        // Retain self strongly until the debounced write flushes or is cancelled, so closing mid-debounce never drops edits.
        draftDebounceTask = Task {
            do { try await Task.sleep(for: delay) } catch { return }
            self.draftDebounceTask = nil
            self.startDraftWriteLoop()
        }
    }

    package func flushDraftSaves() async {
        draftDebounceTask?.cancel()
        draftDebounceTask = nil
        if !pendingDraftOrder.isEmpty { startDraftWriteLoop() }
        while let task = draftWriteTask { await task.value }
    }

    package func persistDraft() async throws {
        guard let subject, pendingCommandID == nil else { return }
        draftDebounceTask?.cancel()
        draftDebounceTask = nil
        removePendingSave(for: subject)
        if !pendingDraftOrder.isEmpty { startDraftWriteLoop() }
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
        guard draftWriteTask == nil, !pendingDraftOrder.isEmpty else { return }
        draftWriteTask = Task { await self.drainPendingDraftSaves() }
    }

    private func drainPendingDraftSaves() async {
        defer { draftWriteTask = nil }
        while !pendingDraftOrder.isEmpty {
            let nextSubject = pendingDraftOrder.removeFirst()
            guard let job = pendingDraftSaves.removeValue(forKey: nextSubject) else { continue }
            do {
                try await job.draft.save(client, subject: nextSubject)
                if subject == nextSubject && draftWriteGeneration == job.generation { draftSaveIssue = nil }
            } catch {
                if subject == nextSubject && draftWriteGeneration == job.generation { draftSaveIssue = ownerIssue(error) }
            }
        }
    }
}
