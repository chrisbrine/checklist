import ChecklistOwner
import Foundation

package struct DraftSource: Hashable, Codable, Sendable {
    package let view: UUID
    package let sequence: Int
    package init(view: UUID, sequence: Int) { (self.view, self.sequence) = (view, sequence) }
}

package enum DraftState: String, Sendable { case held, saved, unsaved }
package enum FilePlace: Equatable, Sendable { case added, beside, earlierForm }

package struct EditReceipt: Sendable {
    package let version: Int
    package let state: DraftState
    package let conflict: Bool
    package let accepted: Bool
}

package struct DraftProjection: Sendable {
    package let fields: [OpaqueID: DraftField]
    package let state: DraftState
    package var reason: String?
    package var conflict: Bool { fields.values.contains { $0.second != nil } }
}

package struct DraftFile: Sendable, Equatable {
    package let name: String
    package let size: Int64?
    package let isReference: Bool
    package let isDirectory: Bool

    init(_ file: AnswerFile) {
        name = file.name.stripText
        size = file.size
        isReference = file.isReference
        isDirectory = file.reference?.kind == .directory
    }
}

package struct DraftField: Sendable {
    package let version: Int
    package let value: WatchValue
    package let second: String?
    package let filesSeen: Int
    package let files: [DraftFile]
    package let pending: [DraftFile]
    package let beside: [DraftFile]
    package let state: DraftState
}

struct DraftClock: Codable, Equatable, Sendable {
    var version = 0
    private(set) var writer: UUID?
    private var boundary = 0

    // Only the most recent uninterrupted run by one source can be newer than seen.
    func permits(_ source: DraftSource, _ seen: Int) -> Bool {
        (0...version).contains(seen) && (seen == version || (writer == source.view && seen >= boundary))
    }

    mutating func tick(_ source: DraftSource) {
        if source.view != writer { boundary = version; writer = source.view }
        version += 1
    }
}

struct DraftHistory: Codable, Equatable, Sendable {
    struct Alternate: Codable, Equatable, Sendable {
        var writer: UUID
        var text: String
        var first: UUID?
    }
    var fields: [OpaqueID: DraftClock] = [:]
    var lists: [OpaqueID: DraftClock] = [:]
    var alternatives: [OpaqueID: Alternate] = [:]
    var beside: [OpaqueID: [AnswerFile]] = [:]
    var uploads: [OpaqueID: FileNote] = [:]
    var edited: Date?
    var name = ""
    var project: String?
    var priorChoices: [OpaqueID: String]?
    var request: OpaqueID?

    var unresolved: Bool { !alternatives.isEmpty || !beside.isEmpty }
}

package struct FileNote: Codable, Equatable, Sendable {
    let source: DraftSource
    let scope: DraftScope
    let field: OpaqueID
    let seen: Int
    let id: UUID
}

extension RequestDraft {
    static let note = "explanation".opaqueID

    func field(_ id: OpaqueID, state: DraftState) -> DraftField {
        let value: WatchValue
        if id == Self.note { value = .string(explanation) }
        else if let items = selections[id], !items.isEmpty {
            value = .object(["selections": .array(items.map { .string($0.rawValue) }), "text": .string(text[id] ?? "")])
        } else { value = .string(text[id] ?? fileNotes[id] ?? "") }
        return DraftField(version: history.fields[id]?.version ?? 0, value: value, second: history.alternatives[id]?.text,
                          filesSeen: history.lists[id]?.version ?? 0, files: files[id, default: []].map(DraftFile.init),
                          pending: pendingFiles.filter { $0.questionID.opaqueID == id }.map { DraftFile($0.file) },
                          beside: history.beside[id, default: []].map(DraftFile.init), state: state)
    }

    mutating func write(_ text: String, to id: OpaqueID, as question: RequestQuestion?) {
        if id == Self.note { explanation = text }
        else if let question {
            updateChoiceText(text, for: id, custom: question.custom, multiple: question.multiple)
        } else { fileNotes[id] = text }
    }
}
