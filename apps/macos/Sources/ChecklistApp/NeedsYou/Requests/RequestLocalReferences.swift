import ChecklistFileReferences
import ChecklistOwner
import Foundation

package struct RelinkRequest: Sendable {
    package let fileIndex: Int
    package let field: String
    package let targetURL: URL
    package let source: DraftSource
    package let filesSeen: Int

    package init(fileIndex: Int, field: String, targetURL: URL, source: DraftSource, filesSeen: Int) {
        (self.fileIndex, self.field, self.targetURL, self.source, self.filesSeen) =
            (fileIndex, field, targetURL, source, filesSeen)
    }
}

extension RequestDesk {
    package func fileChoicePolicy(for field: String, allowsLocalReference: Bool = true) -> FileChoicePolicy? {
        let id = field.opaqueID
        guard let request, !unavailable, !changed,
              let question = request.fileQuestions.first(where: { $0.id.opaqueID == id }) else { return nil }
        let hasPendingCopy = draft.pendingFiles.contains { $0.questionID.opaqueID == id }
        let existing = draft.files[id]?.first?.mode ?? (hasPendingCopy ? .copy : nil)
        return FileChoicePolicy(questionKind: question.kind, existingMode: existing,
                                allowsLocalReference: allowsLocalReference)
    }

    package func attach(
        _ choice: FileChoiceResult, _ note: FileNote,
        signer: any FileProofSigning = MacHostFileProofSigner()
    ) async throws -> FilePlace {
        if choice.mode == .copy {
            guard choice.kind == .file else {
                panels[note.id] = nil
                throw FileReferenceError.directoryRequiresLocalReference
            }
            return try await attach(choice.url, note)
        }
        return try await attachLocalReference(choice, note, signer: signer)
    }

    package func relink(
        _ relinkReq: RelinkRequest,
        signer: any FileProofSigning = MacHostFileProofSigner()
    ) async throws -> SavedLocalReference {
        let id = relinkReq.field.opaqueID
        _ = try note(id, relinkReq.source, relinkReq.filesSeen)
        let (form, question, existing, installation) = try existingReference(at: relinkReq.fileIndex, in: id)
        let target = ReferenceRelinkTarget(attachmentID: existing.attachmentID, expectedRevision: existing.revision)
        let spec = try await buildReferenceSpec(
            form: form, question: question, url: relinkReq.targetURL, kind: existing.kind, relink: target
        )
        let service = FileReferenceService(client: client, signer: signer)
        let updated = try await service.relink(spec, verifyTarget: referenceVerifier(form: form, question: question))
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        try applyRelinkedReference(updated, replacing: existing, in: id, form: form, source: relinkReq.source)
        try await flush()
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        return updated
    }

    private func existingReference(
        at index: Int, in id: OpaqueID
    ) throws -> (OwnerRequest, RequestFileQuestion, SavedLocalReference, InstallationScope) {
        guard let form = request, let installation,
              let question = form.fileQuestions.first(where: { $0.id.opaqueID == id }),
              let currentFiles = draft.files[id], currentFiles.indices.contains(index),
              let existing = currentFiles[index].reference else { throw WatchIssue.changed }
        return (form, question, existing, installation)
    }

    private func applyRelinkedReference(
        _ updated: SavedLocalReference, replacing existing: SavedLocalReference,
        in id: OpaqueID, form: OwnerRequest, source: DraftSource
    ) throws {
        guard request?.draftScope == form.draftScope, !unavailable, !changed,
              var files = draft.files[id],
              let match = files.firstIndex(where: {
                  $0.reference?.attachmentID.opaqueID == existing.attachmentID.opaqueID
                      && $0.reference?.revision == existing.revision
              }) else { throw WatchIssue.changed }
        files[match] = AnswerFile(reference: updated, added: Date())
        draft.files[id] = files
        draft.history.lists[id, default: DraftClock()].tick(source)
        edited()
    }

    private func attachLocalReference(
        _ choice: FileChoiceResult, _ note: FileNote, signer: any FileProofSigning
    ) async throws -> FilePlace {
        let (form, question, installation) = try takeAttachContext(note)
        guard question.matchesQuestionKind(choice.kind) else { throw FileReferenceError.unsupportedKind }
        let initial = placement(note, question)
        guard initial != .earlierForm else { return keepEarlier(choice, note, signer: signer) }
        try validateReferenceEligible(note.field)
        let started = try await beginTrackedAttachment(note, question: question, installation: installation)
        guard started != .earlierForm else { return keepEarlier(choice, note, signer: signer) }
        guard let saved = try await saveLocalReference(choice, form: form, question: question, note: note, signer: signer) else {
            return keepEarlier(choice, note, signer: signer)
        }
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        return try await record(.uploaded(AnswerFile(reference: saved, added: Date())), note, question,
                                beside: initial == .beside || started == .beside)
    }

    private func validateReferenceEligible(_ field: OpaqueID) throws {
        let hasCopy = draft.files[field]?.contains(where: \.isCopy) == true
            || draft.pendingFiles.contains { $0.questionID.opaqueID == field }
        guard !hasCopy else { throw FileReferenceError.mixedFileKinds }
    }

    private func saveLocalReference(
        _ choice: FileChoiceResult, form: OwnerRequest, question: RequestFileQuestion,
        note: FileNote, signer: any FileProofSigning
    ) async throws -> SavedLocalReference? {
        do {
            let spec = try await buildReferenceSpec(
                form: form, question: question, url: choice.url, kind: choice.kind, relink: nil
            )
            let service = FileReferenceService(client: client, signer: signer)
            return try await service.save(spec, verifyTarget: referenceVerifier(form: form, question: question))
        } catch {
            if placement(note, question) == .earlierForm { return nil }
            clearUpload(note)
            throw error
        }
    }

    private func referenceVerifier(form: OwnerRequest, question: RequestFileQuestion) -> @Sendable () async throws -> Void {
        { [client] in
            let current = try await OwnerRequest.read(client, entry: form.entry)
            guard current.fence == form.fence, current.fileQuestions.contains(question) else { throw WatchIssue.changed }
        }
    }

    private func buildReferenceSpec(
        form: OwnerRequest, question: RequestFileQuestion, url: URL,
        kind: LocalReferenceKind, relink: ReferenceRelinkTarget?
    ) async throws -> FileReferenceService.SaveSpec {
        let project = try form.entry.requiredProject()
        guard let taskID = form.record["task_id"].string else { throw ClientError.invalidRequest }
        let ticketRev = try await resolveTicketRevision(form: form, project: project, taskID: taskID)
        let requestContext = ReferenceRequestContext(
            requestID: try form.record.requiredText("id"),
            expectedRevision: try form.record.requiredRevision(),
            formRevision: try form.record.requiredRevision("form_revision"),
            fileRequestID: question.id
        )
        let target = FileProofSignInput.Target(
            projectID: project, taskID: taskID, expectedTicketRevision: ticketRev, kind: kind, url: url
        )
        return FileReferenceService.SaveSpec(target: target, request: requestContext, relink: relink)
    }

    private func resolveTicketRevision(form: OwnerRequest, project: String, taskID: String) async throws -> Int64 {
        if let rev = form.record["task_revision"].integer ?? form.review["task"]["revision"].integer, rev > 0 {
            return rev
        }
        let reply = try await client.ownerRead(["v1", "projects", project, "tickets", taskID], project: project)
        let ticket = reply["task"].fields.isEmpty ? reply : reply["task"]
        guard ticket["id"].string.opaqueID == taskID.opaqueID else { throw WatchIssue.changed }
        return try ticket.requiredRevision()
    }
}

extension RequestFileQuestion {
    func answer(_ draft: RequestDraft) throws -> WatchValue? {
        guard let files = draft.files[id.opaqueID], !files.isEmpty else { return nil }
        guard files.count <= (multiple ? 100 : 1),
              Set(files.map(\.uniqueKey)).count == files.count else { throw ClientError.invalidRequest }
        let copies = files.filter(\.isCopy), refs = files.filter(\.isReference)
        guard copies.isEmpty || refs.isEmpty else { throw FileReferenceError.mixedFileKinds }
        var fields: [String: WatchValue] = ["file_request_id": .string(id)]
        if !refs.isEmpty {
            guard refs.allSatisfy({ $0.reference.map { matchesQuestionKind($0.kind) } == true }) else {
                throw FileReferenceError.unsupportedKind
            }
            fields["reference_refs"] = .array(refs.map(\.wire))
        } else {
            guard kind != "directory" else { throw FileReferenceError.directoryRequiresLocalReference }
            fields["object_refs"] = .array(copies.map(\.wire))
        }
        try addExplanation(from: draft, into: &fields)
        return .object(fields)
    }

    func matchesQuestionKind(_ entryKind: LocalReferenceKind) -> Bool {
        switch kind {
        case "directory": entryKind == .directory
        case "file", "either": entryKind == .file
        default: false
        }
    }

    private func addExplanation(from draft: RequestDraft, into fields: inout [String: WatchValue]) throws {
        guard allowsExplanation,
              let text = draft.fileNotes[id.opaqueID]?.trimmingCharacters(in: .whitespacesAndNewlines),
              !text.isEmpty else { return }
        guard text.utf8.count <= 16_000, !text.utf8.contains(0) else { throw ClientError.invalidRequest }
        fields["explanation"] = .string(text)
    }
}
