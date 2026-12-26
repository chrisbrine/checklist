import ChecklistOwner
import Foundation

extension RequestDesk {
    func consume(_ source: DraftSource) -> Bool {
        guard source.sequence > (sequences[source.view] ?? -1) else { return false }
        sequences[source.view] = source.sequence
        return true
    }

    package func edit(_ field: String, _ value: WatchValue, from source: DraftSource, seen: Int) -> EditReceipt {
        guard request?.short == nil else {
            return EditReceipt(version: 0, state: state, conflict: false, accepted: false)
        }
        return nativeEdit(field, value, from: source, seen: seen)
    }

    func nativeEdit(_ field: String, _ value: WatchValue, from source: DraftSource, seen: Int) -> EditReceipt {
        let id = field.opaqueID
        func receipt(_ accepted: Bool) -> EditReceipt {
            EditReceipt(version: draft.history.fields[id]?.version ?? 0, state: state,
                        conflict: draft.history.alternatives[id] != nil, accepted: accepted)
        }
        guard let request, !unavailable, !changed, !request.allowed.isEmpty, consume(source) else { return receipt(false) }
        let clock = draft.history.fields[id] ?? DraftClock()
        guard (0...clock.version).contains(seen) else { return receipt(false) }
        let question = request.questions.first { $0.id.opaqueID == id }
        if let text = value.string {
            guard editable(id, text: text, question: question, request: request),
                  put(text, question, at: id, from: source, current: clock.permits(source, seen)) else { return receipt(false) }
        } else {
            guard let question, choose(value, for: question) else { return receipt(false) }
        }
        draft.history.fields[id, default: DraftClock()].tick(source)
        edited()
        return receipt(true)
    }

    private func editable(_ id: OpaqueID, text: String, question: RequestQuestion?, request: OwnerRequest) -> Bool {
        guard text.utf8.count <= 65_536, !text.utf8.contains(0) else { return false }
        if id == RequestDraft.note || question?.type == "text" || question?.custom == true { return true }
        return request.fileQuestions.contains { $0.id.opaqueID == id && $0.allowsExplanation }
    }

    private func choose(_ value: WatchValue, for question: RequestQuestion) -> Bool {
        guard case .array(let values) = value, question.type != "text" else { return false }
        let items = values.compactMap(\.string.opaqueID)
        guard items.count == values.count, Set(items).count == items.count,
              items.count <= (question.multiple ? 100 : 1),
              Set(items).isSubset(of: question.options.map(\.id.opaqueID)) else { return false }
        let id = question.id.opaqueID
        draft.selections[id] = items
        if !items.isEmpty && !question.multiple { draft.text[id] = nil }
        return true
    }

    private func put(_ text: String, _ question: RequestQuestion?, at id: OpaqueID,
                     from source: DraftSource, current: Bool) -> Bool {
        if let existing = draft.history.alternatives[id], existing.writer == source.view {
            draft.history.alternatives[id]?.text = text
        } else if (current && draft.history.alternatives[id] == nil) || draft.history.alternatives[id]?.first == source.view {
            draft.write(text, to: id, as: question)
        } else {
            guard draft.history.alternatives[id] == nil else { return false }
            let first = draft.history.fields[id]?.writer
            draft.history.alternatives[id] = .init(writer: source.view, text: text, first: first)
        }
        return true
    }

    package func resolve(_ field: String, seen: Int, useSecond: Bool) {
        let id = field.opaqueID
        guard let request, !unavailable, !changed, draft.history.fields[id]?.version == seen,
              let other = draft.history.alternatives.removeValue(forKey: id) else { return }
        if useSecond { draft.write(other.text, to: id, as: request.questions.first { $0.id.opaqueID == id }) }
        draft.history.fields[id, default: DraftClock()].tick(.init(view: UUID(), sequence: 0))
        edited()
    }
}

@MainActor
final class NativeDraftSource {
    let id = UUID()
    private var sequence = 0
    func next() -> DraftSource {
        sequence += 1
        return .init(view: id, sequence: sequence)
    }

    func displayed(_ draft: RequestDraft, form: OwnerRequest?) -> RequestDraft {
        var result = draft
        for (key, second) in draft.history.alternatives where second.writer == id {
            result.write(second.text, to: key, as: form?.questions.first { $0.id.opaqueID == key })
        }
        return result
    }

    func update(_ value: RequestDraft, from displayed: RequestDraft, on desk: RequestDesk) {
        func send(_ key: OpaqueID, _ change: WatchValue) {
            _ = desk.nativeEdit(key.rawValue, change, from: next(), seen: displayed.history.fields[key]?.version ?? 0)
        }
        if displayed.explanation.opaqueID != value.explanation.opaqueID { send(RequestDraft.note, .string(value.explanation)) }
        for (key, text) in value.fileNotes where displayed.fileNotes[key].opaqueID != text.opaqueID {
            send(key, .string(text))
        }
        for (key, items) in value.selections where displayed.selections[key] != items {
            send(key, .array(items.map { .string($0.rawValue) }))
        }
        for (key, text) in value.text where displayed.text[key].opaqueID != text.opaqueID {
            send(key, .string(text))
        }
    }
}
