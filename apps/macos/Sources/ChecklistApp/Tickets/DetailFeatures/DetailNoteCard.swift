import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct DetailNoteCard: View {
    let note: DetailHistoryRecord
    let client: ChecklistClient?
    let connected: Bool
    let sources: DetailNoteSources
    let correct: () -> Void
    @State private var revisionsOpen = false
    @State private var evidence: EvidenceTarget?
    @State private var representation: EvidenceRepresentation?
    @State private var request: DetailRequestReference?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let author = note.value.text("actor_display", "author") {
                Label(author, systemImage: "bubble.left").checklistFont(.captionStrong)
            }
            text(note.value)
            facts(note.value, fields: ["origin", "created_at", "corrects_message_id", "retracts_message_id",
                                       "correction_of", "retraction_of"])
                .checklistFont(.caption)
            revisions
            actions
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
        .sheet(isPresented: Binding(get: { evidence != nil }, set: { if !$0 { evidence = nil } })) {
            if let evidence, let representation {
                DetailRichMediaPreview(target: evidence, representation: representation, client: client,
                                       connected: connected)
            }
        }
        .sheet(item: $request) { reference in
            if let client, connected {
                DetailRequestPreview(reference: reference, client: client, response: note.value["human_response_id"].string.opaqueID)
            }
        }
        .onChange(of: connected) { _, live in
            if !live { evidence = nil; request = nil }
        }
    }

    @ViewBuilder private var actions: some View {
        if let client {
            DetailDeliveryView(subject: note.target, message: note.id, client: client, connected: connected)
            if note.canRequestCorrection {
                Button("Correct or retract…", action: correct).disabled(!connected)
            }
            if let reference = DetailRequestReference(note: note) {
                Button("View saved response") { request = reference }.disabled(!connected)
            }
        }
    }

    @ViewBuilder private var revisions: some View {
        let revisions = note.value["note_revisions"].array
        let state = note.value["note_revision_state"].string
        if !revisions.isEmpty || state == "retracted" || state == "corrected" {
            DisclosureGroup(state == "retracted" ? "Retracted · original retained" : "Corrected · original retained",
                            isExpanded: $revisionsOpen) {
                revisionCards(revisions)
            }
        }
    }

    @ViewBuilder private func revisionCards(_ revisions: [WatchValue]) -> some View {
        ForEach(Array(revisions.enumerated()), id: \.offset) { _, revision in
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text(revision["kind"].string == "retraction" ? "Retraction" : "Correction")
                    .checklistFont(.captionStrong)
                text(revision)
                facts(revision, fields: ["created_at", "direction_effect", "origin", "actor_display"])
            }
        }
        if note.value["note_revisions_truncated"].bool == true {
            Text("More corrections are available on other history pages.").foregroundStyle(.secondary)
        }
    }

    private func text(_ record: WatchValue) -> some View {
        DetailText(note: record, rawContent: sources[record["id"].string], openMedia: inspect)
    }

    private func inspect(_ ref: DetailMediaReference) {
        guard connected, case .ticket(let id) = note.target else { return }
        representation = ref.representation
        evidence = ref.target(on: id)
    }
}

private struct DetailRichMediaPreview: View {
    let target: EvidenceTarget
    let representation: EvidenceRepresentation
    let client: ChecklistClient?
    let connected: Bool

    var body: some View {
        ScrollView {
            EvidenceView(target: target, client: client, connected: connected)
                .padding(Spacing.page)
        }
        .safeAreaInset(edge: .top, alignment: .leading) {
            Text("Linked \(representation.rawValue)").checklistFont(.captionStrong)
                .padding(.horizontal, Spacing.page)
        }
        .frame(minWidth: 430, minHeight: 380)
    }
}
