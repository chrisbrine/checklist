import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaGroupAction: Identifiable {
    let row: MediaRow
    let disposition: String
    var id: String { row.id }
}

struct MediaGroupInspection: View {
    let api: MediaClient
    let header: WatchValue
    let action: MediaGroupAction
    let changed: () -> Void
    var access = MediaRoundAccess()

    @Environment(\.dismiss) private var dismiss
    @State private var item: WatchValue?
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            heading(action.row.title)
            if let issue { MediaError(message: issue) }
            if let item { review(item) } else if issue == nil { ProgressView("Opening item…") }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.page).frame(width: 650)
        .task(id: access.refresh) { await load() }
    }

    private func review(_ item: WatchValue) -> some View {
        ScrollView {
            if canReview(item) {
                MediaSelectedReview(item: item, round: header, client: api.client,
                                    preferredDisposition: action.disposition, changed: changed)
            } else { MediaRetainedInspection(item: item, client: api.client) }
        }.frame(maxHeight: 460)
    }

    private func canReview(_ item: WatchValue) -> Bool {
        access.allowsWrites && (item["published"].bool == true ||
            header["type_revision"]["schema"]["layout"]["review_in_draft"].bool == true)
    }

    private func load() async {
        do {
            let current = try await api.exact(.item(round: header.requiredText("id"), id: action.row.id))
            try Task.checkCancellation()
            guard current["target"]["id"].string.opaqueID == action.row.record["target_id"].string.opaqueID else {
                throw WatchIssue.changed
            }
            item = current
            issue = nil
        } catch where !Task.isCancelled {
            item = nil
            issue = ownerIssue(error)
        } catch {}
    }
}

