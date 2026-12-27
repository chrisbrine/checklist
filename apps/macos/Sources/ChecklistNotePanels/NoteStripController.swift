import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import Foundation
import Observation
import SwiftUI

/// Native bottom note strip state machine conforming to `TicketStripPort`.
/// Guarantees: changed receiver stops send, lost reply retries the exact command ID (one note),
/// and unsent drafts survive reload, connection drop, and restart via the durable vault.
@MainActor @Observable
package final class NoteStripController: TicketStripPort {
    private let client: ChecklistClient
    private let performer: any HandOutPerforming
    private let onDidSend: @MainActor () -> Void

    package private(set) var selection: TicketSelectionIntent?
    package private(set) var subject: NoteSubject?
    package private(set) var title = ""
    package private(set) var key = ""
    package var draft = NoteStripDraft()
    package private(set) var destination: NoteDestination?
    package private(set) var pendingCommandID: String?
    package private(set) var outcome = NoteStripOutcome.none
    package private(set) var busy = false
    package private(set) var recipientsChanged = false
    package var confirming = false
    package private(set) var focusToken = UUID()
    @ObservationIgnored private var loadTask: Task<Void, Never>?
    @ObservationIgnored private var loadGeneration = 0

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
        }
        guard let subject, pendingCommandID == nil else { return }
        let snapshot = draft
        Task { [client] in try? await snapshot.save(client, subject: subject) }
    }

    package func updateRouting(_ routing: NoteStripRouting) {
        draft.routing = routing
        confirming = false
        guard let subject, pendingCommandID == nil else { return }
        let snapshot = draft
        Task { [client] in try? await snapshot.save(client, subject: subject) }
    }

    package func updateAttachments(_ items: [NoteAttachmentItem]) {
        draft.attachments = Array(items.prefix(NoteAttachmentItem.maxPerNote))
        guard let subject, pendingCommandID == nil else { return }
        let snapshot = draft
        Task { [client] in try? await snapshot.save(client, subject: subject) }
    }

    package func confirmCurrentRecipients() {
        guard let destination else { return }
        draft.destinationToken = destination.token
        recipientsChanged = false
        if case .refused = outcome { outcome = .none }
    }

    package func restoreAndLoad(subject: NoteSubject) async {
        loadTask?.cancel()
        loadTask = nil
        await runLoad(subject: subject)
    }

    private func runLoad(subject: NoteSubject) async {
        guard !Task.isCancelled else { return }
        loadGeneration += 1
        let generation = loadGeneration
        busy = true
        defer { if generation == loadGeneration { busy = false } }
        do {
            try await restoreDurableState(for: subject)
            guard generation == loadGeneration, !Task.isCancelled else { return }
            try await loadHeader(for: subject)
            guard generation == loadGeneration, !Task.isCancelled else { return }
            let fresh = try await NoteDestination.read(client, subject: subject)
            guard generation == loadGeneration, !Task.isCancelled else { return }
            applyFreshDestination(fresh)
        } catch is CancellationError { return }
        catch { if generation == loadGeneration { outcome = .refused(ownerIssue(error)) } }
    }

    package func refreshDestination() async {
        guard let subject, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            applyFreshDestination(try await NoteDestination.read(client, subject: subject))
        } catch { outcome = .refused(ownerIssue(error)) }
    }

    package func persistDraft() async throws {
        guard let subject, pendingCommandID == nil else { return }
        try await draft.save(client, subject: subject)
    }

    /// Sends the current note bound to the displayed destination; refuses if recipients changed.
    @discardableResult
    package func send() async -> OwnerResult? {
        guard let subject, let destination, canSend else { return nil }
        if !draft.destinationToken.isEmpty, draft.destinationToken.opaqueID != destination.token.opaqueID {
            markRecipientsChanged(destination)
            return nil
        }
        draft.destinationToken = destination.token
        return await execute(subject: subject, destination: destination, retryID: nil)
    }

    /// Explicitly checks or retries the exact retained command after an uncertain/lost reply.
    @discardableResult
    package func checkReceipt() async -> OwnerResult? {
        guard let subject, let pendingCommandID, !busy else { return nil }
        let dest = destination ?? NoteDestination(subject: subject, token: draft.destinationToken, recipients: [])
        return await execute(subject: subject, destination: dest, retryID: pendingCommandID)
    }

    private func execute(subject: NoteSubject, destination: NoteDestination, retryID: String?) async -> OwnerResult? {
        busy = true
        defer { busy = false }
        let journal = NoteStripDraft.journal(for: subject)
        do {
            if retryID == nil { try await draft.save(client, subject: subject) }
            let scope = try await client.currentScope()
            let action = try NoteCommandBuilder.buildAction(
                destination: destination, spec: draft.commandSpec(), subjectKey: journal.form, client: client
            )
            let result: OwnerResult = if let retryID {
                try await action.retry(retryID, using: client, scope: scope, feature: journal)
            } else {
                try await action.send(using: client, scope: scope,
                                      feature: .init(scope: journal, content: JSONEncoder().encode(draft)))
            }
            try await settle(result, subject: subject, journal: journal)
            return result
        } catch {
            await handleSendError(error, subject: subject, journal: journal)
            return nil
        }
    }

    private func settle(_ result: OwnerResult, subject: NoteSubject, journal: DraftScope) async throws {
        switch result {
        case .pending(let commandID):
            pendingCommandID = commandID
            outcome = .uncertain(commandID: commandID)
        case .committed(let commandID, let data):
            try await client.retireFeature(journal, commandID: commandID, removeDraft: true)
            pendingCommandID = nil
            draft = NoteStripDraft(destinationToken: destination?.token ?? "")
            confirming = false
            recipientsChanged = false
            let savedMsg = data["delivery_status"].string == "saved_for_pickup" ? "Note saved for pickup." : "Note sent."
            outcome = .saved(message: savedMsg, canUndo: false)
            onDidSend()
        }
    }

    private func handleSendError(_ error: any Error, subject: NoteSubject, journal: DraftScope) async {
        pendingCommandID = (try? await client.featureCommand(for: journal))?.id
        if let pendingCommandID {
            outcome = .uncertain(commandID: pendingCommandID)
            return
        }
        if error as? WatchIssue == .changed, let fresh = try? await NoteDestination.read(client, subject: subject) {
            markRecipientsChanged(fresh)
            return
        }
        outcome = .refused(ownerIssue(error))
    }

    private func restoreDurableState(for subject: NoteSubject) async throws {
        let journal = NoteStripDraft.journal(for: subject)
        if let pending = try await client.featureCommand(for: journal) {
            pendingCommandID = pending.id
            if let bytes = pending.content { draft = try JSONDecoder().decode(NoteStripDraft.self, from: bytes) }
            outcome = .uncertain(commandID: pending.id)
            return
        }
        pendingCommandID = nil
        draft = try await NoteStripDraft.read(client, subject: subject) ?? NoteStripDraft()
        if case .uncertain = outcome { outcome = .none }
    }

    private func applyFreshDestination(_ fresh: NoteDestination) {
        let hadToken = !draft.destinationToken.isEmpty
        let tokenChanged = hadToken && draft.destinationToken.opaqueID != fresh.token.opaqueID
        let listChanged = destination.map { $0.recipients != fresh.recipients } ?? false
        if pendingCommandID == nil, !draft.body.isEmpty, tokenChanged || listChanged {
            markRecipientsChanged(fresh)
            return
        }
        destination = fresh
        recipientsChanged = false
        if pendingCommandID == nil { draft.destinationToken = fresh.token }
    }

    private func markRecipientsChanged(_ fresh: NoteDestination) {
        destination = fresh
        recipientsChanged = true
        confirming = false
        outcome = .refused("Recipients changed. Review who will receive this note before sending.")
    }

    private func loadHeader(for subject: NoteSubject) async throws {
        let id = subject.id
        switch subject {
        case .ticket:
            let reply = try await client.ownerRead(["v1", "projects", id.project, "tickets", id.id], project: id.project)
            let task = reply["task"].fields.isEmpty ? reply : reply["task"]
            key = TicketPanelText.plain(task["key"].string ?? id.id)
            title = TicketPanelText.plain(task["title"].string ?? key)
        case .triage:
            let reply = try await client.ownerRead(["v1", "projects", id.project, "triages"], project: id.project,
                                                   arguments: [.init(name: "triage_id", value: id.id)])
            let row = reply["triage"].fields.isEmpty ? reply["groups"].array.first ?? reply : reply["triage"]
            key = TicketPanelText.plain(row["key"].string ?? id.id)
            title = TicketPanelText.plain(row["name"].string ?? key)
        }
    }

    private static func subject(for selection: TicketSelectionIntent) -> NoteSubject {
        subject(project: selection.project, target: selection.target)
    }

    private static func subject(project: TicketID, target: TicketSelectionTarget) -> NoteSubject {
        switch target {
        case .ticket(let id): .ticket(WatchID(project.rawValue, id.rawValue))
        case .triage(let id): .triage(WatchID(project.rawValue, id.rawValue))
        }
    }
}
