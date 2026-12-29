import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import Foundation

extension NoteStripController {
    package func restoreAndLoad(subject: NoteSubject) async {
        loadTask?.cancel()
        loadTask = nil
        self.subject = subject
        await runLoad(subject: subject)
    }

    package func refreshDestination() async {
        guard let subject, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            applyFreshDestination(try await NoteDestination.read(client, subject: subject))
        } catch {
            if pendingCommandID == nil { outcome = .refused(ownerIssue(error)) }
        }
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
        draft.pendingDestination = PendingDestinationSnapshot(token: destination.token, recipients: destination.recipients)
        return await execute(subject: subject, destination: destination, retryID: nil)
    }

    /// Explicitly checks or retries the exact retained command using its original persisted destination,
    /// so receipt recovery succeeds even if server recipients changed, departed, or destination reload failed.
    @discardableResult
    package func checkReceipt() async -> OwnerResult? {
        guard let subject, let pendingCommandID, !busy else { return nil }
        let original = pendingDestination(for: subject)
        return await execute(subject: subject, destination: original, retryID: pendingCommandID)
    }

    /// Resolves `@mentions` via `message_mentions_prepare` bound to the current body digest and destination.
    @discardableResult
    package func resolveMentions() async -> Bool {
        guard case .ticket = subject, let subject, let destination, !busy,
              pendingCommandID == nil, !draft.routing.requiresConfirmation, draft.isValid else { return false }
        busy = true
        defer { busy = false }
        let fullBody = NoteCommandBuilder.composedBody(body: draft.body, attachments: draft.attachments)
        let digest = Data(fullBody.utf8).ownerDigest
        do {
            let scope = try await client.currentScope()
            let action = try NoteCommandBuilder.prepareMentionsAction(
                destination: destination, body: fullBody, client: client
            )
            let result = try await action.send(using: client, scope: scope)
            return try await applyMentionResult(result, subject: subject, digest: digest)
        } catch {
            outcome = .refused(ownerIssue(error))
            return false
        }
    }

    func runLoad(subject: NoteSubject) async {
        guard !Task.isCancelled else { return }
        loadGeneration += 1
        let generation = loadGeneration
        busy = true
        defer { if generation == loadGeneration { busy = false } }
        do {
            try await loadAll(subject: subject, generation: generation)
        } catch is CancellationError { return }
        catch {
            if generation == loadGeneration, pendingCommandID == nil {
                outcome = .refused(ownerIssue(error))
            }
        }
    }

    private func loadAll(subject: NoteSubject, generation: Int) async throws {
        try await restoreDurableState(for: subject, generation: generation)
        guard isCurrentLoad(generation) else { return }
        try await loadHeader(for: subject)
        guard isCurrentLoad(generation) else { return }
        let fresh = try await NoteDestination.read(client, subject: subject)
        guard isCurrentLoad(generation) else { return }
        applyFreshDestination(fresh)
    }

    private func isCurrentLoad(_ generation: Int) -> Bool {
        generation == loadGeneration && !Task.isCancelled
    }

    private func execute(subject: NoteSubject, destination: NoteDestination, retryID: String?) async -> OwnerResult? {
        busy = true
        defer { busy = false }
        let journal = NoteStripDraft.journal(for: subject)
        do {
            await flushDraftSaves()
            if retryID == nil { try await draft.save(client, subject: subject) }
            let scope = try await client.currentScope()
            let action = try NoteCommandBuilder.buildAction(
                destination: destination, spec: draft.commandSpec(), subjectKey: journal.form, client: client,
                restoringTriageDraft: retryID != nil && draft.pendingDestination == nil
            )
            let result: OwnerResult = if let retryID {
                try await action.retry(retryID, using: client, scope: scope, feature: journal)
            } else {
                try await action.send(using: client, scope: scope,
                                      feature: .init(scope: journal, content: try draft.encode(for: subject)))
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
            draftDebounceTask?.cancel(); draftDebounceTask = nil
            removePendingSave(for: subject)
            draftWriteGeneration += 1
            try await client.retireFeature(journal, commandID: commandID, removeDraft: true)
            pendingCommandID = nil
            draftSaveIssue = nil
            draft = NoteStripDraft(destinationToken: destination?.token ?? "")
            confirming = false
            recipientsChanged = false
            resolvedMentionsSummary = nil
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
        draft.pendingDestination = nil
        if error as? WatchIssue == .changed, let fresh = try? await NoteDestination.read(client, subject: subject) {
            let destChanged = destination.map {
                $0.token.opaqueID != fresh.token.opaqueID || $0.recipients != fresh.recipients
            } ?? true
            if destChanged {
                markRecipientsChanged(fresh)
                return
            }
        }
        outcome = .refused(ownerIssue(error))
    }

    private func restoreDurableState(for subject: NoteSubject, generation: Int) async throws {
        await flushDraftSaves()
        guard isCurrentLoad(generation) else { return }
        let journal = NoteStripDraft.journal(for: subject)
        if let pending = try await client.featureCommand(for: journal) {
            guard isCurrentLoad(generation) else { return }
            pendingCommandID = pending.id
            if let bytes = pending.content { draft = try NoteStripDraft.decode(bytes) }
            hydratedSubject = subject
            outcome = .uncertain(commandID: pending.id)
            return
        }
        let restored = try await NoteStripDraft.read(client, subject: subject) ?? NoteStripDraft()
        guard isCurrentLoad(generation) else { return }
        pendingCommandID = nil
        draft = restored
        hydratedSubject = subject
        if case .uncertain = outcome { outcome = .none }
    }

    private func applyFreshDestination(_ fresh: NoteDestination) {
        if pendingCommandID != nil {
            destination = fresh
            return
        }
        let hadToken = !draft.destinationToken.isEmpty
        let tokenChanged = hadToken && draft.destinationToken.opaqueID != fresh.token.opaqueID
        let listChanged = destination.map { $0.recipients != fresh.recipients } ?? false
        if !draft.body.isEmpty, tokenChanged || listChanged {
            markRecipientsChanged(fresh)
            return
        }
        destination = fresh
        recipientsChanged = false
        draft.destinationToken = fresh.token
    }

    private func markRecipientsChanged(_ fresh: NoteDestination) {
        destination = fresh
        recipientsChanged = true
        confirming = false
        outcome = .refused("Recipients changed. Review who will receive this note before sending.")
    }

    private func pendingDestination(for subject: NoteSubject) -> NoteDestination {
        if let snapshot = draft.pendingDestination {
            return snapshot.destination(for: subject)
        }
        return NoteDestination(subject: subject, token: draft.destinationToken, recipients: [])
    }

    private func applyMentionResult(_ result: OwnerResult, subject: NoteSubject, digest: String) async throws -> Bool {
        guard case .committed(_, let data) = result,
              data["body_sha256"].string == digest,
              data["parser"].string == "ordinary-mentions-1" else {
            throw ClientError.invalidResponse
        }
        switch data["state"].string {
        case "prepared":
            guard let token = data["mention_target"].string, !token.isEmpty else { throw ClientError.invalidResponse }
            draft.mentionTarget = token
            draft.mentionBodyDigest = digest
            resolvedMentionsSummary = "Mentions resolved."
            confirming = false
            try? await draft.save(client, subject: subject)
            return true
        case "untagged":
            draft.mentionTarget = nil
            draft.mentionBodyDigest = nil
            resolvedMentionsSummary = "No mentions to resolve."
            return true
        case "needs_selection":
            draft.mentionTarget = nil
            draft.mentionBodyDigest = nil
            resolvedMentionsSummary = nil
            outcome = .refused("Clarify ambiguous @mentions before sending.")
            return false
        default:
            throw ClientError.invalidResponse
        }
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

    static func subject(for selection: TicketSelectionIntent) -> NoteSubject {
        subject(project: selection.project, target: selection.target)
    }

    static func subject(project: TicketID, target: TicketSelectionTarget) -> NoteSubject {
        switch target {
        case .ticket(let id): .ticket(WatchID(project.rawValue, id.rawValue))
        case .triage(let id): .triage(WatchID(project.rawValue, id.rawValue))
        }
    }
}
