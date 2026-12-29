import ChecklistFileReferences
import ChecklistOwner
import Foundation

extension RequestDesk {
    func note(_ id: OpaqueID, _ source: DraftSource, _ seen: Int) throws -> FileNote {
        guard let request, !unavailable, !changed, consume(source), request.fileQuestions.contains(where: { $0.id.opaqueID == id }),
              draft.history.lists[id, default: DraftClock()].permits(source, seen) else { throw WatchIssue.changed }
        return FileNote(source: source, scope: request.draftScope, field: id, seen: seen, id: UUID())
    }

    package func beginFiles(_ field: String, from source: DraftSource, filesSeen: Int) throws -> FileNote {
        let note = try note(field.opaqueID, source, filesSeen)
        panels[note.id] = request
        return note
    }

    package func cancelFiles(_ note: FileNote) { panels[note.id] = nil }

    package func attach(_ file: URL, _ note: FileNote) async throws -> FilePlace {
        let (form, question, installation) = try takeAttachContext(note)
        let copyChoice = FileChoiceResult(url: file, mode: .copy, kind: .file)
        let initial = placement(note, question)
        guard initial != .earlierForm else { return keepEarlier(copyChoice, note) }
        try validateCopyEligible(note.field, question: question)
        let started = try await beginTrackedAttachment(note, question: question, installation: installation)
        guard started != .earlierForm else { return keepEarlier(copyChoice, note) }
        let upload = prepareUpload(file, form, question, note)
        let result: AnswerFileUpload.Result
        do { result = try await upload.stage() }
        catch {
            if placement(note, question) == .earlierForm { return keepEarlier(copyChoice, note) }
            clearUpload(note)
            throw error
        }
        attempts[note.field] = nil
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        return try await record(result, note, question, beside: initial == .beside || started == .beside)
    }

    func takeAttachContext(_ note: FileNote) throws -> (OwnerRequest, RequestFileQuestion, InstallationScope) {
        guard let form = panels.removeValue(forKey: note.id), form.draftScope == note.scope,
              let question = form.fileQuestions.first(where: { $0.id.opaqueID == note.field }),
              let installation else { throw WatchIssue.changed }
        return (form, question, installation)
    }

    func beginTrackedAttachment(
        _ note: FileNote, question: RequestFileQuestion, installation: InstallationScope
    ) async throws -> FilePlace {
        draft.history.uploads[note.id.uuidString.opaqueID] = note
        edited()
        try await flush()
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        return placement(note, question)
    }

    private func validateCopyEligible(_ field: OpaqueID, question: RequestFileQuestion) throws {
        guard question.kind != "directory" else { throw FileReferenceError.directoryRequiresLocalReference }
        guard draft.files[field]?.contains(where: \.isReference) != true else { throw FileReferenceError.mixedFileKinds }
    }

    private func prepareUpload(_ file: URL, _ form: OwnerRequest, _ question: RequestFileQuestion,
                               _ note: FileNote) -> AnswerFileUpload {
        let retry = attempts[note.field].flatMap { $0.file == file && $0.request.fence == form.fence ? $0 : nil }
        let upload = retry ?? AnswerFileUpload(file: file, request: form, question: question, client: client)
        attempts[note.field] = upload
        return upload
    }

    func clearUpload(_ note: FileNote) {
        if draft.history.uploads.removeValue(forKey: note.id.uuidString.opaqueID) != nil { edited() }
    }

    func keepEarlier(_ choice: FileChoiceResult, _ note: FileNote, signer: (any FileProofSigning)? = nil) -> FilePlace {
        guard request != nil, installation != nil else { return .earlierForm }
        clearUpload(note)
        earlierPanels[note.id] = EarlierFileChoice(note: note, choice: choice, signer: signer)
        return .earlierForm
    }

    func useEarlier(_ id: UUID, _ version: UUID) async throws {
        guard self.version == version, let earlier = earlierPanels[id] else { throw WatchIssue.changed }
        let seen = draft.history.lists[earlier.note.field]?.version ?? 0
        let renewed = try beginFiles(earlier.note.field.rawValue, from: .init(view: UUID(), sequence: 1), filesSeen: seen)
        if earlier.choice.mode == .localReference {
            _ = try await attach(earlier.choice, renewed, signer: earlier.signer ?? MacHostFileProofSigner())
        } else {
            _ = try await attach(earlier.choice.url, renewed)
        }
        earlierPanels[id] = nil
    }

    func placement(_ note: FileNote, _ question: RequestFileQuestion) -> FilePlace {
        guard request?.draftScope == note.scope, !unavailable, !changed else { return .earlierForm }
        return draft.place(note, question)
    }

    func record(_ result: AnswerFileUpload.Result, _ note: FileNote, _ question: RequestFileQuestion,
                        beside: Bool) async throws -> FilePlace {
        guard let installation else { throw ClientError.revoked }
        if request?.draftScope != note.scope {
            try await client.updateDraft(note.scope) { data in
                guard let data else { throw WatchIssue.changed }
                var previous = try JSONDecoder().decode(RequestDraft.self, from: data)
                previous.receive(result, note, beside: true)
                return try JSONEncoder().encode(previous)
            }
            if case .uploaded(let file) = result,
               file.isCopy,
               request?.fileQuestions.contains(where: { $0.id.opaqueID == note.field }) == true {
                draft.history.beside[note.field, default: []].append(file)
                edited()
            }
            return .earlierForm
        }
        let place = placement(note, question)
        draft.receive(result, note, beside: beside || place != .added)
        edited()
        try await flush()
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        return beside && place == .added ? .beside : place
    }

    package func remove(_ file: Int, in field: String, from source: DraftSource, filesSeen: Int) throws {
        let id = field.opaqueID
        _ = try note(id, source, filesSeen)
        guard var files = draft.files[id], files.indices.contains(file) else { throw WatchIssue.changed }
        files.remove(at: file)
        draft.files[id] = files.isEmpty ? nil : files
        if files.isEmpty { draft.fileNotes[id] = nil }
        draft.history.lists[id, default: DraftClock()].tick(source)
        edited()
    }

    package func checkUpload(_ file: Int, in field: String, from source: DraftSource,
                             filesSeen: Int) async throws -> FilePlace {
        let id = field.opaqueID
        let check = try note(id, source, filesSeen)
        let pending = draft.pendingFiles.filter { $0.questionID.opaqueID == id }
        guard pending.indices.contains(file), let request,
              let question = request.fileQuestions.first(where: { $0.id.opaqueID == id }) else { throw WatchIssue.changed }
        let item = pending[file]
        let original = item.note ?? check
        guard let uploaded = try await item.recover(using: client, request: request) else {
            throw ClientError.outcomeUnknown(item.id)
        }
        guard draft.pendingFiles.contains(item) else { throw WatchIssue.changed }
        return try await record(.uploaded(uploaded), original, question, beside: item.beside == true)
    }

    func resolveFile(_ index: Int, field: OpaqueID, use: Bool, version: UUID) {
        guard self.version == version else { return }
        try? settleFile(index, in: field.rawValue, from: .init(view: UUID(), sequence: 1),
                        filesSeen: draft.history.lists[field]?.version ?? 0, use: use)
    }

    package func settleFile(_ index: Int, in name: String, from source: DraftSource, filesSeen: Int, use: Bool) throws {
        let field = name.opaqueID
        _ = try note(field, source, filesSeen)
        guard let request, var items = draft.history.beside[field], items.indices.contains(index),
              let question = request.fileQuestions.first(where: { $0.id.opaqueID == field }) else { throw WatchIssue.changed }
        let file = items.remove(at: index)
        if use {
            let existing = draft.files[field, default: []]
            guard existing.count < (question.multiple ? 100 : 1) else { throw WatchIssue.changed }
            guard !(question.kind == "directory" && file.isCopy) else { throw FileReferenceError.directoryRequiresLocalReference }
            guard existing.allSatisfy({ $0.mode == file.mode }) else { throw FileReferenceError.mixedFileKinds }
            draft.files[field, default: []].append(file)
        }
        draft.history.beside[field] = items.isEmpty ? nil : items
        draft.history.lists[field, default: DraftClock()].tick(source)
        edited()
    }
}

extension RequestDraft {
    func place(_ note: FileNote, _ question: RequestFileQuestion) -> FilePlace {
        let clock = history.lists[note.field] ?? DraftClock()
        let room = files[note.field, default: []].count < (question.multiple ? 100 : 1)
        return room && clock.permits(note.source, note.seen) ? .added : .beside
    }

    mutating func receive(_ result: AnswerFileUpload.Result, _ note: FileNote, beside: Bool) {
        let id = note.field
        history.uploads[note.id.uuidString.opaqueID] = nil
        switch result {
        case .uploaded(let file):
            pendingFiles.removeAll { $0.file == file }
            let existing = files[id, default: []]
            let modeConflict = !existing.allSatisfy { $0.mode == file.mode }
            if beside || modeConflict { history.beside[id, default: []].append(file) }
            else if !existing.contains(file) { files[id, default: []].append(file) }
        case .pending(var pending):
            pending.note = note
            pending.beside = beside
            pendingFiles.append(pending)
        }
        history.lists[id, default: DraftClock()].tick(note.source)
    }
}
