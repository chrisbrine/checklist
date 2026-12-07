import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaItemDetail: View {
    let api: MediaClient
    let header: WatchValue
    let row: MediaRow
    let openTicket: (WatchID) -> Void
    let changed: () -> Void
    var access = MediaRoundAccess()

    @State private var item: WatchValue?
    @State private var issue: String?
    @State private var linking = false
    @State private var refresh = UUID()

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.control) {
                if let issue { MediaError(message: issue) }
                if let item { detail(item) }
                else if issue == nil { ProgressView("Opening selected item…") }
            }.frame(maxWidth: .infinity, alignment: .leading)
                .padding(.leading, Spacing.small)
        }
        .task(id: [access.refresh, refresh]) { await load() }
        .sheet(isPresented: $linking) {
            if let item {
                MediaTicketLink(api: api, target: .item(item)) { linking = false; reload() }
            }
        }
        .environment(\.evidencePlayback, .init(image: { AnyView(EvidenceFramePreview(url: $0)) },
                                                  comparison: { MediaPlayback.comparison($0) ?? EvidenceFramePreview.comparison($0) }))
    }

    private func detail(_ item: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            title(item)
            if hasReview(item) {
                MediaSelectedReview(item: item, round: header, client: api.client, changed: reload)
            } else {
                MediaRetainedInspection(item: item, client: api.client)
            }
            if access.allowsWrites { MediaItemActions(api: api, header: header, item: item, changed: reload) }
            MediaExamplesView(api: api, round: header, itemID: row.id)
        }
    }

    private func title(_ item: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(item["target"].text("title") ?? row.title).checklistFont(.sectionTitle)
            if let task = item["task"]["id"].string {
                Button(item["task"].text("key", "title") ?? "Open ticket") {
                    openTicket(WatchID(api.project, task))
                }.buttonStyle(.link)
            }
            if access.allowsWrites, ["draft", "open"].contains(header["state"].string ?? "") {
                Button("Link item ticket…") { linking = true }
            }
        }
    }

    private func hasReview(_ item: WatchValue) -> Bool {
        guard access.allowsWrites else { return false }
        switch header["state"].string {
        case "open": return item["published"].bool == true
        case "draft":
            return header["type_revision"]["schema"]["layout"]["review_in_draft"].bool == true &&
                (item["publication_ready"].bool ?? item["target"]["publication_ready"].bool) == true
        default: return false
        }
    }

    private func reload() {
        refresh = UUID()
        changed()
    }

    private func load() async {
        do {
            let value = try await api.exact(.item(round: header.requiredText("id"), id: row.id))
            try Task.checkCancellation()
            guard value["target"]["id"].string.opaqueID == row.record["target_id"].string.opaqueID else {
                throw WatchIssue.changed
            }
            item = value
            issue = nil
        } catch is CancellationError {} catch {
            if !Task.isCancelled { item = nil; issue = ownerIssue(error) }
        }
    }
}
