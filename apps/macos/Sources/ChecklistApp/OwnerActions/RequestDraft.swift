import ChecklistTransport
import Foundation

struct RequestDraft: Codable, Equatable, Sendable {
    var text: [OpaqueID: String] = [:]
    var selections: [OpaqueID: [OpaqueID]] = [:]
    var files: [OpaqueID: [AnswerFile]] = [:]
    var fileNotes: [OpaqueID: String] = [:]
    var pendingFiles: [AnswerFileUpload.Pending] = []
    var explanation = ""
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
    }
}

struct AnswerFile: Codable, Equatable, Sendable {
    let objectID: String
    let objectVersion: Int64
    let sha256: String
    let name: String
    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.objectID.opaqueID == rhs.objectID.opaqueID && lhs.objectVersion == rhs.objectVersion &&
            lhs.sha256 == rhs.sha256 && lhs.name == rhs.name
    }
    var wire: WatchValue {
        .object(["object_id": .string(objectID), "object_version": .integer(objectVersion), "sha256": .string(sha256)])
    }
}
