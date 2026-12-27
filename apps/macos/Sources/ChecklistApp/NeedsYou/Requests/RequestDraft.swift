import ChecklistFileReferences
import ChecklistOwner
import ChecklistTransport
import Foundation

struct RequestDraft: Codable, Equatable, Sendable {
    var text: [OpaqueID: String] = [:]
    var selections: [OpaqueID: [OpaqueID]] = [:]
    var files: [OpaqueID: [AnswerFile]] = [:]
    var fileNotes: [OpaqueID: String] = [:]
    var pendingFiles: [AnswerFileUpload.Pending] = []
    var explanation = ""
    var history = DraftHistory()

    var isEmpty: Bool {
        text.values.allSatisfy(\.isEmpty) && selections.values.allSatisfy(\.isEmpty) &&
            files.isEmpty && fileNotes.isEmpty && pendingFiles.isEmpty && explanation.isEmpty &&
            !history.unresolved && history.uploads.isEmpty
    }
    mutating func chooseOption(_ option: OpaqueID, for id: OpaqueID, multiple: Bool, selected: Bool) {
        if multiple {
            if selected { selections[id]?.removeAll { $0 == option } } else { selections[id, default: []].append(option) }
        } else {
            selections[id] = selected ? [] : [option]
            if !selected { text[id] = nil }
        }
    }
    mutating func updateChoiceText(_ value: String, for id: OpaqueID, custom: Bool, multiple: Bool) {
        text[id] = value
        if custom && !multiple && !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { selections[id] = [] }
    }
    func choices(in form: OwnerRequest) -> [OpaqueID: String] {
        var result: [OpaqueID: String] = [:]
        for question in form.questions {
            let key = question.id.opaqueID
            let labels = question.options.filter { selections[key]?.contains($0.id.opaqueID) == true }
            if !labels.isEmpty { result[key] = labels.map(\.title).joined(separator: ", ") }
        }
        return result
    }

    func clearingCommitted() -> Self { Self(pendingFiles: pendingFiles) }

    func reconciled(from old: OwnerRequest, to current: OwnerRequest) -> Self {
        let unchangedText = current.questions.filter { question in
            question.type == "text" && old.questions.contains(question)
        }
        // Choices, file selections and checks always require a fresh selection.
        return Self(text: text.filter { entry in unchangedText.contains { $0.id.opaqueID == entry.key } },
                    explanation: explanation)
    }
}

extension RequestDraft {
    private struct LegacyKey: CodingKey {
        let stringValue: String
        var intValue: Int? { nil }
        init(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { return nil }
    }

    init(from decoder: any Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        // Older drafts stored JSON objects. OpaqueID dictionaries encode as key/value pairs.
        func readMap<Value: Decodable>(_ key: CodingKeys) throws -> [OpaqueID: Value] {
            if (try? fields.nestedUnkeyedContainer(forKey: key)) != nil {
                return try fields.decode([OpaqueID: Value].self, forKey: key)
            }
            let legacy = try fields.nestedContainer(keyedBy: LegacyKey.self, forKey: key)
            return try Dictionary(uniqueKeysWithValues: legacy.allKeys.map { ($0.stringValue.opaqueID, try legacy.decode(Value.self, forKey: $0)) })
        }
        text = try readMap(.text)
        selections = try readMap(.selections)
        files = try readMap(.files)
        if fields.contains(.fileNotes) { fileNotes = try readMap(.fileNotes) }
        pendingFiles = try fields.decode([AnswerFileUpload.Pending].self, forKey: .pendingFiles)
        explanation = try fields.decode(String.self, forKey: .explanation)
        history = try fields.decodeIfPresent(DraftHistory.self, forKey: .history) ?? DraftHistory()
    }
}

struct AnswerFile: Codable, Equatable, Sendable {
    let objectID: String
    let objectVersion: Int64
    let sha256: String
    let name: String
    var size: Int64? = nil
    var added: Date? = nil
    var reference: SavedLocalReference? = nil
    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.objectID.opaqueID == rhs.objectID.opaqueID && lhs.objectVersion == rhs.objectVersion &&
            lhs.sha256 == rhs.sha256 && lhs.name == rhs.name && lhs.reference == rhs.reference
    }
    var wire: WatchValue {
        if let reference { return reference.wire }
        return .object(["object_id": .string(objectID), "object_version": .integer(objectVersion), "sha256": .string(sha256)])
    }
}

extension AnswerFile {
    init(reference: SavedLocalReference, added: Date? = nil) {
        self.init(
            objectID: reference.attachmentID,
            objectVersion: reference.revision,
            sha256: reference.sha256,
            name: reference.name,
            size: reference.size,
            added: added,
            reference: reference
        )
    }

    var isReference: Bool { reference != nil }
    var isCopy: Bool { reference == nil }
    var mode: FileSelectionMode { isReference ? .localReference : .copy }
    var uniqueKey: OpaqueID {
        if let reference { return "ref:\(reference.attachmentID)".opaqueID }
        return "obj:\(objectID)".opaqueID
    }
}
