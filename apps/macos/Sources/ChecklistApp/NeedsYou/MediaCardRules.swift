import ChecklistStyle
import ChecklistTransport
import Foundation

/// The plain label of a take: character, action, direction and take, only from the field values (CL-421).
package enum MediaTakeLabel {
    private static let directions = ["N": "North", "NE": "North-east", "E": "East", "SE": "South-east", "S": "South",
                                     "SW": "South-west", "W": "West", "NW": "North-west"]

    /// Without any of these values there is no such label.
    package static func text(_ metadata: WatchValue) -> String? {
        let fields = ["character", "animation_label", "direction", "take"].map { words(metadata[$0].display) }
        guard fields.contains(where: { $0 != nil }) else { return nil }
        let direction = fields[2].map { directions[metadata["direction"].display?.uppercased().filter(\.isLetter) ?? ""] ?? $0 }
        let take = fields[3].map { $0.lowercased().hasPrefix("take") ? $0 : "Take \($0)" }
        return [fields[0] ?? "Character not set", fields[1] ?? "Action not set", direction ?? "Direction not set", take ?? "Take not set"]
            .joined(separator: " · ")
    }

    /// The rate that the item states. Without one, a clip keeps its own.
    static func rate(_ metadata: WatchValue) -> Double? {
        metadata["frame_rate"].display.flatMap(Double.init).flatMap { (0.1...120).contains($0) ? $0 : nil }
    }

    private static func words(_ value: String?) -> String? {
        let text = (value ?? "").split { $0 == "_" || $0.isWhitespace }.joined(separator: " ")
        return text.isEmpty ? nil : text.prefix(1).uppercased() + text.dropFirst()
    }
}

/// The newest current agent suggestion that the card can keep. It is advice and never a decision (CL-428).
struct MediaSuggestion: Equatable {
    static let choices = ["accepted", "changes_requested", "needs_look"]

    let id: String
    let disposition: String
    let note: String
    private let author: String?
    private let fromCheck: Bool

    init?(_ item: WatchValue) {
        guard ["", "pending", "stale"].contains(item["disposition"].string ?? ""),
              let row = item["agent_suggestions"].array.first(where: { Self.choices.contains($0["disposition"].string ?? "") }),
              let id = row["id"].string, !id.isEmpty, let disposition = row["disposition"].string else { return nil }
        self.id = id
        self.disposition = disposition
        note = Self.trimmed(row["note"].string)
        // The server has no name for a worker and says so with these words.
        let name = Self.trimmed(row["author_display"].string)
        author = name.isEmpty || name == "Recorded worker" ? nil : name
        fromCheck = row["source"].string == "check"
    }

    var isFlag: Bool { disposition != "accepted" }

    var reason: String {
        let who = author ?? "the agent that prepared this round"
        if isFlag { return "Flagged\(fromCheck ? " from checks" : "") by \(who). Keep it or change it." }
        return "Accept suggested by \(who). Keep it or change it."
    }

    func clear(from review: MediaReview, using client: ChecklistClient) async throws {
        let action = try OwnerAction("media_suggestion_dismiss", project: review.entry.id.project, subject: id, fields: [
            "round_id": .string(review.roundID), "suggestion_id": .string(id),
        ]) {}
        if case .pending(let command) = try await action.send(using: client, scope: client.currentScope()) {
            throw ClientError.outcomeUnknown(command)
        }
    }

    /// The owner changed neither the choice nor the note.
    func keeps(_ disposition: String, note: String) -> Bool { disposition == self.disposition && Self.trimmed(note) == self.note }

    private static func trimmed(_ text: String?) -> String { (text ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }
}

extension MediaReview {
    var suggestion: MediaSuggestion? { MediaSuggestion(item) }
    var metadata: WatchValue { target["metadata"] }

    /// The owner's own decision, or exactly the suggestion that the owner keeps, with the same checks and fences.
    func action(for choice: MediaDecisionConfirmation, inspected: MediaInspection?, client: ChecklistClient) throws -> OwnerAction {
        let own = try decision(choice.disposition, note: choice.note, winner: choice.winner, inspected: inspected, client: client)
        guard let kept = choice.suggestion else { return own }
        guard let suggestion, suggestion.id == kept, suggestion.keeps(choice.disposition, note: choice.note)
        else { throw WatchIssue.changed }
        var fields = fence.fields
        fields["suggestion_id"] = .string(suggestion.id)
        return try OwnerAction("media_adopt_suggestion", project: entry.id.project, subject: entry.id.id, fields: fields) {
            let current = try await Self.read(client, entry: entry, checkListedTarget: false)
            guard current.fence == fence, current.inspection == inspected, !current.hasContextAttention, current.suggestion == suggestion,
                  current.dispositions.contains(choice.disposition) else { throw WatchIssue.changed }
        }
    }
}

/// The pictures of an item: its takes, the one comparison piece beside them, and other references (CL-421).
/// The first video reference wins, because the owner compares takes. Without one it is the first picture in layout order.
struct MediaPieces {
    struct Piece {
        let original: MediaOriginal
        let label: String
    }

    let main: [Piece]
    let others: [Piece]
    /// Originals that the page cannot draw, such as a sound or a document.
    let rest: [MediaOriginal]

    init(_ originals: [MediaOriginal], item: WatchValue, schema: WatchValue) {
        let drawn = originals.filter { $0.canInspect && $0.inlineText == nil && TakeKind(name: $0.name) != nil }
        rest = originals.filter { !drawn.contains($0) && $0.canInspect }
        let layout = schema["layout"], one = layout["reference_slot_id"].string.map { [$0] } ?? []
        let order = layout["reference_slot_ids"].array.compactMap(\.string) + one
        let slots = Self.slots(item)
        let references = drawn.compactMap { original in
            slots[original.reference].flatMap { slot in order.firstIndex(of: slot).map { (original: original, slot: slot, place: $0) } }
        }.sorted { $0.place < $1.place }
        let named = references.map { row -> Piece in
            let label = schema["slots"].array.first { $0["id"].string == row.slot }?["label"].string
            return Piece(original: row.original, label: label ?? words(row.slot))
        }
        let compared = named.first { TakeKind(name: $0.original.name) == .movie } ?? named.first
        let takes = drawn.filter { original in !references.contains { $0.original == original } }
        main = takes.map { Piece(original: $0, label: compared == nil ? "Take" : "New take") } + (compared.map { [$0] } ?? [])
        others = named.filter { $0.original != compared?.original }
    }

    /// The slot of each reference ID.
    private static func slots(_ item: WatchValue) -> [OpaqueID: String] {
        let rows = item["originals"].array
        var slots: [OpaqueID: String] = [:]
        for slot in item["candidates"].array.flatMap({ $0["slots"].array }) {
            guard let id = slot["slot_id"].string else { continue }
            let row = rows.first { row in
                ["object_id", "attachment_id"].contains { slot[$0].string != nil && slot[$0].string.opaqueID == row[$0].string.opaqueID } ||
                    slot["reference_id"].string != nil && slot["reference_id"].string.opaqueID == row["reference_id"].string.opaqueID
            }
            if let reference = row?["reference_id"].string { slots[reference.opaqueID] = id }
        }
        return slots
    }
}

private func words(_ slot: String) -> String { slot.prefix(1).uppercased() + slot.dropFirst().replacingOccurrences(of: "_", with: " ") }

private extension MediaOriginal {
    var reference: OpaqueID {
        switch self {
        case .attachment(let id, _), .unversionedAttachment(let id, _, _), .managed(let id, _, _, _, _, _): id
        case .inline: "".opaqueID
        }
    }
}
