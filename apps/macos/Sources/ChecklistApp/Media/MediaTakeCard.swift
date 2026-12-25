import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

extension EnvironmentValues {
    /// The controls above a round. The card page scrolls them away with its cards.
    @Entry var mediaHeader = AnyView(EmptyView())
    /// Set on the simple page of still pictures, until the owner asks for the options.
    @Entry var hidesMediaPickers = false
}

/// The pickers above a round. They can go away, and the errors beside them stay.
struct MediaPickers<Content: View>: View {
    @Environment(\.hidesMediaPickers) private var isHidden
    @ViewBuilder let content: () -> Content

    var body: some View { if !isHidden { content() } }
}

/// One take of the round page. Its pictures play beside its decision, and no other screen comes first.
struct MediaTakeCard: View {
    let api: MediaClient
    let header: WatchValue
    let row: MediaRow
    let selected: Bool
    let access: MediaRoundAccess
    let select: () -> Void
    let inspect: () -> Void
    let changed: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            HStack(alignment: .firstTextBaseline, spacing: Spacing.control) {
                Button(MediaTakeTitle.make(row), action: select).buttonStyle(.link).checklistFont(.bodyStrong)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                MediaCardState(row: row, selected: selected)
                Spacer(minLength: Spacing.none)
                Button("Closer look…", action: inspect).buttonStyle(.link).checklistFont(.caption)
            }
            if row.record["target_id"].string == nil { Text("This item has no take yet.").foregroundStyle(.secondary) }
            else if reviews { MediaSelectedReview(item: listed, round: header, client: api.client, changed: changed) }
            else { MediaRetainedTake(api: api, header: header, row: row, refresh: access.refresh).id(row.record["target_id"].string) }
        }
        .padding(Spacing.small).background(Card.background, in: RoundedRectangle(cornerRadius: Radius.medium))
        .accessibilityElement(children: .contain)
    }

    private var reviews: Bool {
        guard access.allowsWrites else { return false }
        let inDraft = header["type_revision"]["schema"]["layout"]["review_in_draft"].bool == true
        return header["state"].string == "open" || (header["state"].string == "draft" && inDraft && row.record["publication_ready"].bool != false)
    }

    /// The review reads the item itself. It refuses another target than the one that this row shows.
    private var listed: WatchValue {
        .object(["id": .string(row.id), "target": .object(["id": row.record["target_id"], "title": .string(row.title)]),
                 "publication_ready": .boolean(row.record["publication_ready"].bool != false)])
    }
}

/// A take that nobody can decide here, such as one of a closed round. Its pictures play all the same.
private struct MediaRetainedTake: View {
    let api: MediaClient
    let header: WatchValue
    let row: MediaRow
    let refresh: UUID?
    @State private var item: WatchValue?
    @State private var issue: String?
    @State private var attempt = 0

    var body: some View {
        Group {
            if let issue {
                MediaError(message: issue)
                Button("Retry") { attempt += 1 }
            }
            if let item { MediaRetainedInspection(item: item, client: api.client, schema: header["type_revision"]["schema"]) }
            else if issue == nil { ProgressView("Opening item…") }
        }
        .task(id: Read(change: refresh, attempt: attempt)) {
            do { (item, issue) = (try await api.item(row, in: header), nil) }
            catch { if !Task.isCancelled { issue = ownerIssue(error) } }
        }
    }

    private struct Read: Equatable {
        let change: UUID?
        let attempt: Int
    }
}

extension MediaClient {
    /// The item of a row, with the target that the row shows.
    func item(_ row: MediaRow, in header: WatchValue) async throws -> WatchValue {
        let item = try await exact(.item(round: header.requiredText("id"), id: row.id))
        try Task.checkCancellation()
        guard item["target"]["id"].string.opaqueID == row.record["target_id"].string.opaqueID else { throw WatchIssue.changed }
        return item
    }

    /// How the card page treats a failed read of an original.
    static func judge(_ error: any Error) -> TakePage.Failure {
        switch error {
        case is CancellationError: .ended
        case ClientError.stale, ClientError.offline, ClientError.transferInterrupted: .busy
        default: .final
        }
    }
}
