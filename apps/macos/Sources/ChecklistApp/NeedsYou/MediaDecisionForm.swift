import ChecklistStyle
import SwiftUI

extension MediaReview {
    /// The server refuses a longer decision note or context reason.
    static let textLimit = 4_000
    static let noteRequired = ["changes_requested", "excluded"]

    /// The dispositions that the server offers for this item and this app can sign.
    var dispositions: [String] {
        item["owner_dispositions"].array.compactMap(\.string)
            .filter(["accepted", "changes_requested", "needs_look", "excluded"].contains)
    }

    /// How the pictures and the picker name one of several candidates.
    static func candidate(_ place: Int) -> String { "Candidate \(place + 1)" }

    /// The candidate that an approval signs.
    func approved(_ winner: String?) -> String? {
        let chosen = winner ?? (candidates.count == 1 ? candidates[0] : nil)
        return candidates.first { $0.opaqueID == chosen.opaqueID }
    }
}

/// The one thing that still blocks a media action, in the order the owner meets it.
/// `MediaReview.decision` refuses exactly the choices that have a step here.
package enum MediaDecisionStep {
    static func inspection(_ review: MediaReview, inspected: Set<MediaOriginal>) -> String? {
        if review.evidence.isEmpty { return "This item has no original to inspect, so it cannot be decided." }
        if review.hasUnversionedOriginal { return ownerIssue(MediaInspectionIssue.heldVersionMissing) }
        let left = review.evidence.filter { !inspected.contains($0) }
        guard !left.isEmpty else { return nil }
        return "Open each original above first: \(left.map(\.name).joined(separator: ", "))."
    }

    static func decision(_ review: MediaReview, inspected: Set<MediaOriginal>, choice: MediaDecisionConfirmation) -> String? {
        any(review, inspected: inspected) ?? disposition(choice, for: review) ?? note(choice.note, for: choice.disposition)
    }

    /// What blocks every choice.
    static func any(_ review: MediaReview, inspected: Set<MediaOriginal>) -> String? {
        if review.state != "open" { return "This round is not open for decisions." }
        if review.hasContextAttention { return "The round’s context changed. An agent must update the round first." }
        return inspection(review, inspected: inspected)
    }

    private static func disposition(_ choice: MediaDecisionConfirmation, for review: MediaReview) -> String? {
        if choice.disposition.isEmpty { return "Choose a disposition." }
        if !review.dispositions.contains(choice.disposition) {
            return "This item does not allow “\(title(choice.disposition))”."
        }
        guard choice.disposition == "accepted", review.approved(choice.winner) == nil else { return nil }
        if review.candidates.isEmpty { return "This item has no candidate to approve. Choose another disposition." }
        return "Choose the approved candidate."
    }

    package static func note(_ text: String, for disposition: String) -> String? {
        self.text(text, name: "decision note", required: MediaReview.noteRequired.contains(disposition))
    }

    package static func reason(_ text: String) -> String? { self.text(text, name: "reason", required: true) }

    /// The server allows a longer direction than a note.
    package static func direction(_ text: String) -> String? { self.text(text, name: "direction", required: true, limit: 16_000) }

    private static func text(_ text: String, name: String, required: Bool, limit: Int = MediaReview.textLimit) -> String? {
        let count = text.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars.count
        if count == 0 { return required ? "Add a \(name)." : nil }
        guard count > limit else { return nil }
        return "Shorten the \(name) to \(limit.formatted()) characters. It has \(count.formatted())."
    }

    static func title(_ disposition: String) -> String { disposition == "accepted" ? "Approve" : label(disposition) }
}

struct MediaDecisionForm: View {
    let review: MediaReview
    let inspected: Set<MediaOriginal>
    @Binding var disposition: String
    @Binding var note: String
    @Binding var winner: String
    let decide: (MediaDecisionConfirmation) -> Void

    var body: some View {
        if !review.dispositions.isEmpty {
            Picker("Disposition", selection: $disposition) {
                Text("Choose…").tag("")
                ForEach(review.dispositions, id: \.self) { Text(MediaDecisionStep.title($0)).tag($0) }
            }
            if disposition == "accepted", review.candidates.count > 1 { MediaCandidatePicker(review: review, winner: $winner) }
            TextField("Decision note", text: $note, axis: .vertical).textFieldStyle(.roundedBorder)
            OwnerStepButton("Sign decision for \(review.target.text("title") ?? review.targetID)",
                            blocked: MediaDecisionStep.decision(review, inspected: inspected, choice: choice),
                            prominent: true) { decide(choice) }
        }
    }

    /// A saved draft can hold a candidate that this item no longer asks for.
    private var choice: MediaDecisionConfirmation {
        .init(disposition: disposition, note: note, winner: review.candidates.count > 1 && !winner.isEmpty ? winner : nil)
    }
}

struct MediaCandidatePicker: View {
    let review: MediaReview
    @Binding var winner: String

    var body: some View {
        Picker("Approved candidate", selection: Binding(get: { winner.opaqueID }, set: { winner = $0.rawValue })) {
            Text("Choose…").tag("".opaqueID)
            ForEach(Array(review.candidates.enumerated()), id: \.element.opaqueID) { place, id in
                Text("\(MediaReview.candidate(place)) · \(id)").tag(id.opaqueID)
            }
        }
    }
}

struct MediaReviewSummary: View {
    let review: MediaReview
    let title: String

    var body: some View {
        Text(review.target.text("title") ?? title).checklistFont(.title).accessibilityAddTraits(.isHeader)
        facts(review.round, fields: ["title", "state", "revision", "context_id", "observed_context_token"])
        facts(review.target, fields: ["id", "revision", "review_basis_signature", "published_from_target_id"])
        if review.item["decision"] != .null {
            Text("Previous decision").checklistFont(.sectionTitle)
            facts(review.item["decision"], fields: ["disposition", "note", "created_at", "target_id"])
        }
        if review.evidence.isEmpty { Text("Evidence for this target is unavailable.").foregroundStyle(.secondary) }
        if review.hasUnversionedOriginal { Text(ownerIssue(MediaInspectionIssue.heldVersionMissing)).foregroundStyle(.secondary) }
    }
}

struct MediaReadyItems: View {
    let items: [MediaSelection]
    let decided: String

    var body: some View {
        LazyVStack(alignment: .leading) {
            ForEach(items, id: \.id.opaqueID) { item in
                VStack(alignment: .leading) {
                    Text(item.id.opaqueID == decided.opaqueID ? "\(item.title) · decision item" : item.title)
                    Text("Revision \(item.revision) · \(item.target) · \(item.basis)")
                        .font(.caption.monospaced()).textSelection(.enabled)
                }
            }
        }
    }
}

/// What became of the actions of a review, in the order in which the owner takes them.
struct MediaReceipts: View {
    let notice: String?
    let context: OwnerResult?
    let publication: OwnerResult?
    let decision: OwnerResult?
    let busy: Bool
    let acknowledge: ((OwnerResult) -> Void)?
    let refresh: () -> Void

    var body: some View {
        if let notice { Text(notice).foregroundStyle(.secondary) }
        if let context { OwnerReceiptView(result: context, title: "Context action", recover: refresh) }
        if let publication {
            OwnerReceiptView(result: publication, title: "Publication", recover: refresh)
            if case .committed = publication, decision == nil { Text("Decision pending") }
        }
        if let decision { OwnerReceiptView(result: decision, title: "Decision", recover: refresh) }
        if let decision, case .committed(_, let data) = decision {
            facts(data, fields: ["target_id", "disposition"])
            if let acknowledge { Button("Acknowledge receipt") { acknowledge(decision) }.disabled(busy) }
        }
    }
}
