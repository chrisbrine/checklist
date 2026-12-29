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
    package static func rate(_ metadata: WatchValue, _ schema: WatchValue) -> Double? {
        let layout = schema["layout"], field = layout["frame_rate_field_id"].string ?? "frame_rate"
        return [metadata[field], layout["frame_rate"]].compactMap { $0.display.flatMap(Double.init) }.first { (1...240).contains($0) }
    }

    private static func words(_ value: String?) -> String? {
        let text = (value ?? "").split { $0 == "_" || $0.isWhitespace }.joined(separator: " ")
        return text.isEmpty ? nil : text.prefix(1).uppercased() + text.dropFirst()
    }
}

/// The newest current agent suggestion that the card can keep. It is advice and never a decision (CL-428).
package struct MediaSuggestion: Equatable {
    static let choices = ["accepted", "changes_requested", "needs_look"]

    package let id: String
    package let disposition: String
    package let note: String
    /// The candidate that an approval of this suggestion signs.
    package let winner: String?
    private let author: String?
    private let fromCheck: Bool

    package init?(_ item: WatchValue, selecting selected: String? = nil) {
        guard ["", "pending", "stale"].contains(item["disposition"].string ?? ""),
              let row = item["agent_suggestions"].array.first(where: { (selected == nil || $0["id"].string == selected) && (selected == nil ? Self.choices : Self.choices + ["excluded"]).contains($0["disposition"].string ?? "") }),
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

    package var isFlag: Bool { ["changes_requested", "needs_look"].contains(disposition) }

    package var reason: String {
        let who = author ?? "the agent that prepared this round"
        if disposition == "excluded" { return "Exclude suggested by \(who)." }
        if isFlag { return "Flagged\(fromCheck ? " from checks" : "") by \(who). Keep it or change it." }
        return "Accept suggested by \(who). Keep it or change it."
    }

    package func dismissal(_ review: MediaReview, _ client: ChecklistClient) throws -> OwnerAction {
        guard isFlag, Self(review.item, selecting: id) == self else { throw WatchIssue.changed }
        return try OwnerAction("media_suggestion_dismiss", project: review.entry.id.project, subject: id, fields: [
            "round_id": .string(review.roundID), "suggestion_id": .string(id),
        ]) { try await review.recheck(client) }
    }

    func clear(from review: MediaReview, using client: ChecklistClient) async throws {
        if case .pending(let command) = try await dismissal(review, client).send(using: client, scope: client.currentScope()) {
            throw ClientError.outcomeUnknown(command)
        }
    }

    /// The owner changed neither the choice nor the note, and picked no other candidate.
    package func keeps(_ disposition: String, note: String, winner: String?) -> Bool {
        guard disposition == self.disposition, Self.trimmed(note) == self.note else { return false }
        return disposition != "accepted" || winner == nil || winner.opaqueID == self.winner.opaqueID
    }

    private static func trimmed(_ text: String?) -> String { (text ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }
}

extension MediaReview {
    package var suggestion: MediaSuggestion? { MediaSuggestion(item) }
    package var metadata: WatchValue { target["metadata"] }

    /// The owner's own decision, or exactly the suggestion that the owner keeps, with the same checks and fences.
    func action(for choice: MediaDecisionConfirmation, inspected: MediaInspection?, client: ChecklistClient) throws -> OwnerAction {
        let own = try decision(choice.disposition, note: choice.note, winner: choice.winner, inspected: inspected, client: client)
        guard let kept = choice.suggestion else { return own }
        guard let suggestion = MediaSuggestion(item, selecting: kept), suggestion.keeps(choice.disposition, note: choice.note, winner: choice.winner)
        else { throw WatchIssue.changed }
        var fields = fence.fields
        fields["suggestion_id"] = .string(suggestion.id)
        return try OwnerAction("media_adopt_suggestion", project: entry.id.project, subject: entry.id.id, fields: fields) {
            try await recheck(client)
        }
    }

    package func recheck(_ client: ChecklistClient) async throws {
        let current = try await Self.read(client, entry: entry, checkListedTarget: false)
        guard matches(current), !current.hasContextAttention else { throw WatchIssue.changed }
    }

    package func matches(_ current: Self) -> Bool {
        entry.id == current.entry.id && state == current.state && fence == current.fence &&
            inspection == current.inspection && item == current.item && round["type_revision"] == current.round["type_revision"]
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
        let orderIndex = Dictionary(order.enumerated().map { ($0.element, $0.offset) }, uniquingKeysWith: { first, _ in first })
        let slotLabels = Self.slotLabels(schema)
        let indexed = Self.indexSlots(item)
        let own = layout["primary_slot_id"].string
        let known = originals.filter { $0.inlineText == nil }.map { original in
            let uses = indexed.slots[original.reference] ?? []
            let reference = uses.last.flatMap { slot in orderIndex[slot].map { ($0, slotLabels[slot] ?? words(slot)) } }
            return (original, uses, reference: reference, place: indexed.candidatePlace[original.reference])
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

    private struct IndexedSlots {
        var slots: [OpaqueID: [String]] = [:]
        var candidatePlace: [OpaqueID: Int] = [:]
    }

    private static func slotLabels(_ schema: WatchValue) -> [String: String] {
        var labels: [String: String] = [:]
        for row in schema["slots"].array {
            if let id = row["id"].string, labels[id] == nil, let label = row["label"].string { labels[id] = label }
        }
        return labels
    }

    /// Single-pass O(N) indexing of slot uses and first candidate placement for every original reference ID.
    private static func indexSlots(_ item: WatchValue) -> IndexedSlots {
        let lookup = OriginalLookup(item["originals"].array)
        let ids = item["target"]["candidate_ids"].array.map(\.string.opaqueID)
        let placeByCandidate = ids.count > 1 ? Dictionary(ids.enumerated().map { ($0.element, $0.offset) }, uniquingKeysWith: { first, _ in first }) : [:]
        var indexed = IndexedSlots()
        var firstCandidate: [OpaqueID: OpaqueID] = [:]
        for candidate in item["candidates"].array {
            let candidateID = candidate["id"].string.opaqueID
            for slot in candidate["slots"].array {
                guard let id = slot["slot_id"].string, let reference = lookup.reference(for: slot) else { continue }
                indexed.slots[reference, default: []].append(id)
                guard firstCandidate[reference] == nil, let candidateID else { continue }
                firstCandidate[reference] = candidateID
                if let place = placeByCandidate[candidateID] { indexed.candidatePlace[reference] = place }
            }
        }
        return indexed
    }

    private struct OriginalLookup {
        private var byObject: [OpaqueID: (index: Int, reference: OpaqueID)] = [:]
        private var byAttachment: [OpaqueID: (index: Int, reference: OpaqueID)] = [:]
        private var byReference: [OpaqueID: (index: Int, reference: OpaqueID)] = [:]

        init(_ rows: [WatchValue]) {
            for (index, row) in rows.enumerated() {
                let reference = row["reference_id"].string.opaqueID
                guard let reference else { continue }
                if let objectID = row["object_id"].string.opaqueID, byObject[objectID] == nil {
                    byObject[objectID] = (index, reference)
                }
                if let attachmentID = row["attachment_id"].string.opaqueID, byAttachment[attachmentID] == nil {
                    byAttachment[attachmentID] = (index, reference)
                }
                if byReference[reference] == nil { byReference[reference] = (index, reference) }
            }
        }

        func reference(for slot: WatchValue) -> OpaqueID? {
            var best: (index: Int, reference: OpaqueID)?
            for hit in [
                slot["object_id"].string.opaqueID.flatMap { byObject[$0] },
                slot["attachment_id"].string.opaqueID.flatMap { byAttachment[$0] },
                slot["reference_id"].string.opaqueID.flatMap { byReference[$0] },
            ] {
                if let hit, best == nil || hit.index < best!.index { best = hit }
            }
            return best?.reference
        }
    }
}

private func words(_ slot: String) -> String { slot.prefix(1).uppercased() + slot.dropFirst().replacingOccurrences(of: "_", with: " ") }

extension MediaOriginal {
    package var reference: OpaqueID {
        switch self {
        case .attachment(let id, _), .unversionedAttachment(let id, _, _), .managed(let id, _, _, _, _, _): id
        case .inline: "".opaqueID
        }
    }
}
