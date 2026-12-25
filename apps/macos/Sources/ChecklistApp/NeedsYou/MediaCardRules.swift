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
    static func rate(_ metadata: WatchValue, _ schema: WatchValue) -> Double? {
        let layout = schema["layout"], field = layout["frame_rate_field_id"].string ?? "frame_rate"
        return [metadata[field], layout["frame_rate"]].compactMap { $0.display.flatMap(Double.init) }.first { (1...240).contains($0) }
    }

    private static func words(_ value: String?) -> String? {
        let text = (value ?? "").split { $0 == "_" || $0.isWhitespace }.joined(separator: " ")
        return text.isEmpty ? nil : text.prefix(1).uppercased() + text.dropFirst()
    }
}

/// A value on the card that a suggestion may fill in. What the suggestion filled in belongs to it and leaves with it.
/// What the owner typed or picked belongs to the owner: it stays, and only it is saved.
struct MediaAdvised: Equatable {
    private(set) var own = ""
    private(set) var isOwn = false
    private var advice = ""
    private var suggestion: String?

    var value: String { isOwn ? own : advice }

    /// What the owner entered in a view. Only in a view that shows the advice, the suggestion's own words are the suggestion's again.
    mutating func write(_ text: String, isAdvised: Bool) {
        isOwn = !isAdvised || advice.isEmpty || text != advice
        own = isOwn ? text : ""
    }

    /// What this Mac kept for the owner is the owner's, also when an agent says the same.
    mutating func restore(_ text: String) { (own, isOwn) = (text, true) }

    /// Fills in the advice of a new suggestion, once, where the owner has nothing.
    mutating func follow(_ suggestion: String?, _ advice: String?) {
        guard suggestion != self.suggestion else { return }
        (self.suggestion, self.advice) = (suggestion, advice ?? "")
        if own.isBlank { (own, isOwn) = ("", false) }
    }
}

/// The newest current agent suggestion that the card can keep. It is advice and never a decision (CL-428).
struct MediaSuggestion: Equatable {
    static let choices = ["accepted", "changes_requested", "needs_look"]

    let id: String
    let disposition: String
    let note: String
    /// The candidate that an approval of this suggestion signs.
    let winner: String?
    private let author: String?
    private let fromCheck: Bool

    init?(_ item: WatchValue) {
        guard ["", "pending", "stale"].contains(item["disposition"].string ?? ""),
              let row = item["agent_suggestions"].array.first(where: { Self.choices.contains($0["disposition"].string ?? "") }),
              let id = row["id"].string, !id.isEmpty, let disposition = row["disposition"].string else { return nil }
        self.id = id
        self.disposition = disposition
        note = Self.trimmed(row["note"].string)
        winner = item["suggestions"].array.first { $0["id"].string == id }?["winner_id"].string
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

    /// The owner changed neither the choice nor the note, and picked no other candidate.
    func keeps(_ disposition: String, note: String, winner: String?) -> Bool {
        guard disposition == self.disposition, Self.trimmed(note) == self.note else { return false }
        return disposition != "accepted" || winner == nil || winner.opaqueID == self.winner.opaqueID
    }

    private static func trimmed(_ text: String?) -> String { (text ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }
}

extension MediaReview {
    var suggestion: MediaSuggestion? { MediaSuggestion(item) }
    var metadata: WatchValue { target["metadata"] }

    /// The owner's own decision, or exactly the suggestion that the owner keeps, with the same checks and fences.
    func action(for choice: MediaDecisionConfirmation, inspected: MediaInspection?, client: ChecklistClient) throws -> OwnerAction {
        let own = try decision(choice.disposition, note: choice.note, winner: choice.winner, inspected: inspected, client: client)
        guard let kept = choice.suggestion else { return own }
        guard let suggestion, suggestion.id == kept, suggestion.keeps(choice.disposition, note: choice.note, winner: choice.winner)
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

/// The files of an item for its card, from what the server says about slots and candidates. `TakeArrangement` puts them side by side.
struct MediaPieces {
    typealias Piece = TakeArrangement<MediaOriginal>.Piece

    let main: [Piece]
    let others: [Piece]
    /// Originals that the page cannot draw, such as a sound or a document.
    let rest: [MediaOriginal]
    /// The names of the candidates by their place.
    let names: [String]
    let hasPlayer: Bool

    init(_ originals: [MediaOriginal], item: WatchValue, schema: WatchValue) {
        rest = originals.filter { $0.canInspect && ($0.inlineText != nil || TakeKind(name: $0.name) == nil) }
        let layout = schema["layout"], one = layout["reference_slot_id"].string.map { [$0] } ?? []
        let order = layout["reference_slot_ids"].array.compactMap(\.string) + one
        let slots = Self.slots(item), own = layout["primary_slot_id"].string
        let known = originals.filter { $0.inlineText == nil }.map { original in
            let uses = slots[original.reference] ?? []
            return (original, uses, reference: uses.last.flatMap { Self.reference($0, in: order, schema) }, place: Self.candidate(of: original.reference, in: item))
        }
        let names = TakeKind.names(of: item["target"]["candidate_ids"].array.count, known.filter { $0.reference == nil }.map { ($0.place, $0.0.name) })
        let files = known.map { original, uses, reference, place -> (TakeFile<MediaOriginal>, name: String) in
            let name = place.map { names[$0] }
            var file = TakeFile(original, name: original.name, reference: reference, candidate: name,
                                issue: original.canInspect ? nil : ownerIssue(MediaInspectionIssue.heldVersionMissing))
            file.isOwn = own.map(uses.contains)
            return (file, name: name ?? "")
        }
        // The server lists candidates by their ID. By name, the same choices stand in the same order on every card.
        let isStill = originals.allSatisfy { TakeKind(name: $0.name) == .image }
        let arranged = TakeArrangement((isStill ? files.sorted { $0.name < $1.name } : files).map(\.0))
        (main, others, self.names, hasPlayer) = (arranged.main, arranged.others, names, layout["loop"].bool != true && originals.contains { TakeKind(name: $0.name) == .movie })
    }

    /// The place and the label of a slot that the layout lists for references.
    private static func reference(_ slot: String, in order: [String], _ schema: WatchValue) -> (place: Int, label: String)? {
        let label = schema["slots"].array.first { $0["id"].string == slot }?["label"].string
        return order.firstIndex(of: slot).map { ($0, label ?? words(slot)) }
    }

    /// The place of the candidate that shows this original, when the owner chooses between several.
    private static func candidate(of reference: OpaqueID, in item: WatchValue) -> Int? {
        let ids = item["target"]["candidate_ids"].array.map(\.string.opaqueID)
        guard ids.count > 1 else { return nil }
        let shown = item["candidates"].array.first { slots(.object(["candidates": .array([$0]), "originals": item["originals"]]))[reference] != nil }
        return shown.flatMap { ids.firstIndex(of: $0["id"].string.opaqueID) }
    }

    /// The slots of each reference ID. The last one says what the file is.
    private static func slots(_ item: WatchValue) -> [OpaqueID: [String]] {
        let rows = item["originals"].array
        var slots: [OpaqueID: [String]] = [:]
        for slot in item["candidates"].array.flatMap({ $0["slots"].array }) {
            guard let id = slot["slot_id"].string else { continue }
            let row = rows.first { row in
                ["object_id", "attachment_id"].contains { slot[$0].string != nil && slot[$0].string.opaqueID == row[$0].string.opaqueID } ||
                    slot["reference_id"].string != nil && slot["reference_id"].string.opaqueID == row["reference_id"].string.opaqueID
            }
            if let reference = row?["reference_id"].string { slots[reference.opaqueID, default: []].append(id) }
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
