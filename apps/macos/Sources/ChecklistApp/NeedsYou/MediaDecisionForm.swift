import ChecklistStyle
import SwiftUI

/// The one thing that still blocks a media action, in the order the owner meets it.
enum MediaDecisionStep {
    static func inspection(_ review: MediaReview, inspected: Set<MediaOriginal>) -> String? {
        if review.evidence.isEmpty { return "This item has no original to inspect, so it cannot be decided." }
        if review.hasUnversionedOriginal { return ownerIssue(MediaInspectionIssue.heldVersionMissing) }
        let left = review.evidence.filter { !inspected.contains($0) }
        guard !left.isEmpty else { return nil }
        return "Open each original above first: \(left.map(\.name).joined(separator: ", "))."
    }

    static func decision(_ review: MediaReview, inspected: Set<MediaOriginal>, disposition: String,
                         note: String, winner: String) -> String? {
        if review.hasContextAttention { return "The round’s context changed. An agent must update the round first." }
        if let blocked = inspection(review, inspected: inspected) { return blocked }
        if disposition.isEmpty { return "Choose a disposition." }
        if disposition == "accepted", review.candidates.count > 1, winner.isEmpty { return "Choose the approved candidate." }
        let empty = note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        if ["changes_requested", "excluded"].contains(disposition), empty { return "Add a decision note." }
        return nil
    }
}

struct MediaDecisionForm: View {
    let review: MediaReview
    let inspected: Set<MediaOriginal>
    @Binding var disposition: String
    @Binding var note: String
    @Binding var winner: String
    let decide: () -> Void

    var body: some View {
        if !choices.isEmpty {
            Picker("Disposition", selection: $disposition) {
                Text("Choose…").tag("")
                ForEach(choices, id: \.self) { choice in
                    Text(choice == "accepted" ? "Approve" : label(choice)).tag(choice)
                }
            }
            if disposition == "accepted", review.candidates.count > 1 { candidatePicker }
            TextField("Decision note", text: $note, axis: .vertical).textFieldStyle(.roundedBorder)
            OwnerStepHint(text: blocked)
            Button("Sign decision for \(review.target.text("title") ?? review.targetID)", action: decide)
                .buttonStyle(.borderedProminent).tint(.checklistAccent)
                .disabled(blocked != nil)
        }
    }

    private var choices: [String] { review.item["owner_dispositions"].array.compactMap(\.string) }

    private var blocked: String? {
        MediaDecisionStep.decision(review, inspected: inspected, disposition: disposition, note: note, winner: winner)
    }

    private var candidatePicker: some View {
        Picker("Approved candidate", selection: Binding(get: { winner.opaqueID }, set: { winner = $0.rawValue })) {
            Text("Choose…").tag("".opaqueID)
            ForEach(review.candidates, id: \.opaqueID) { Text($0).tag($0.opaqueID) }
        }
    }
}
