import ChecklistOwner
import Foundation

extension RequestDesk {
    private func note(_ id: OpaqueID, _ source: DraftSource, _ seen: Int) throws -> FileNote {
        guard let request, !changed, consume(source), request.fileQuestions.contains(where: { $0.id.opaqueID == id }),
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
        guard let form = panels.removeValue(forKey: note.id), form.draftScope == note.scope,
              let question = form.fileQuestions.first(where: { $0.id.opaqueID == note.field }),
              let installation else { throw WatchIssue.changed }
        let initial = placement(note, question)
        guard initial != .earlierForm else { return .earlierForm }
        draft.history.uploads[note.id.uuidString.opaqueID] = note
        edited()
        try await flush()
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        let started = placement(note, question)
        guard started != .earlierForm else { return .earlierForm }
        let retry = attempts[note.field].flatMap { $0.file == file && $0.request.fence == form.fence ? $0 : nil }
        let upload = retry ?? AnswerFileUpload(file: file, request: form, question: question, client: client)
        attempts[note.field] = upload
        let result = try await upload.stage()
        attempts[note.field] = nil
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        let beside = initial == .beside || started == .beside
        return try await record(result, note, question, beside: beside)
    }

    private func placement(_ note: FileNote, _ question: RequestFileQuestion) -> FilePlace {
        guard request?.draftScope == note.scope, !changed else { return .earlierForm }
        return draft.place(note, question)
    }

    private func record(_ result: AnswerFileUpload.Result, _ note: FileNote, _ question: RequestFileQuestion,
                        beside: Bool) async throws -> FilePlace {
        guard let installation else { throw ClientError.revoked }
        if request?.draftScope != note.scope {
            try await client.updateDraft(note.scope) { data in
                guard let data else { throw WatchIssue.changed }
                var previous = try JSONDecoder().decode(RequestDraft.self, from: data)
                previous.receive(result, note, beside: true)
                return try JSONEncoder().encode(previous)
            }
            return .earlierForm
        }
        let place = placement(note, question)
        draft.receive(result, note, beside: beside || place != .added)
        edited()
        try await flush()
        guard try await client.currentScope() == installation else { throw ClientError.revoked }
        return place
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

    func resolveFile(_ index: Int, field: OpaqueID, use: Bool) {
        guard let request, var items = draft.history.beside[field], items.indices.contains(index),
              let question = request.fileQuestions.first(where: { $0.id.opaqueID == field }) else { return }
        let file = items.remove(at: index)
        if use {
            guard draft.files[field, default: []].count < (question.multiple ? 100 : 1) else { return }
            draft.files[field, default: []].append(file)
        }
        draft.history.beside[field] = items.isEmpty ? nil : items
        draft.history.lists[field, default: DraftClock()].tick(.init(view: UUID(), sequence: 0))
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
            if beside { history.beside[id, default: []].append(file) }
            else if !files[id, default: []].contains(file) { files[id, default: []].append(file) }
        case .pending(var pending):
            pending.note = note
            pending.beside = beside
            pendingFiles.append(pending)
        }
        history.lists[id, default: DraftClock()].tick(note.source)
    }
}
