import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// Both workspaces present the same native forms. No page-provided header,
/// revision or list of eligible items can enter an owner command.
struct MediaRoundForm: View {
    let api: MediaClient
    let roundID: String
    let header: WatchValue
    let option: MediaRoundSheet
    let rows: [MediaRow]
    let listing: MediaListOptions
    var item: WatchValue?
    let finish: (MediaRoundState?) -> Void

    var body: some View {
        switch option {
        case .item:
            MediaNamedRecordEditor(api: api, title: "New draft item", method: "media_item_create",
                                   subject: roundID, fields: ["round_id": .string(roundID)]) { _ in finish(nil) }
        case .link:
            MediaTicketLink(api: api, target: .round(header)) { finish(nil) }
        case .publication:
            MediaPublicationSheet(api: api, round: roundID) { finish(.open) }
        case .intake:
            MediaIntakeView(api: api, header: header, initialIntakeID: activeIntake(header)) { finish(nil) }
        case .group: EmptyView() // The native workspace owns the group selection.
        case .context:
            VStack {
                MediaRoundContext(api: api, header: header, changed: { finish(nil) }, expanded: true)
                Button("Done") { finish(nil) }.keyboardShortcut(.cancelAction)
            }.padding().frame(width: 540)
        case .linkItem:
            if let item { MediaTicketLink(api: api, target: .item(item)) { finish(nil) } }
        default: administration
        }
    }

    @ViewBuilder private var administration: some View {
        switch option {
        case .bulk:
            MediaBulkView(api: api, header: header, rows: rows, options: listing) { finish(nil) }
        case .rework:
            MediaReworkView(api: api, header: header, rows: rows) { finish(nil) }
        case .successor:
            MediaSuccessorView(api: api, header: header, rows: rows) { finish(nil) }
        case .cancel, .delete:
            reasonSheet(option, header: header)
        case .close, .archive, .send:
            MediaRoundCommandView(api: api, header: header, option: option) {
                finish(option == .send ? nil : option == .close ? .closed : .archived)
            }
        default: EmptyView()
        }
    }

    private func activeIntake(_ header: WatchValue) -> String? {
        header["intakes"].array.last(where: { ["preview", "partial", "capturing"].contains($0.text("state") ?? "") })?["id"].string
    }

    private func reasonSheet(_ option: MediaRoundSheet, header: WatchValue) -> some View {
        MediaRoundReasonView(api: api, header: header, deleting: option == .delete) {
            finish(option == .cancel ? .canceled : nil)
        }
    }
}

extension MediaWorkspace {
    package func form(_ option: MediaRoundSheet, round: String, item: String?, done: @escaping () -> Void) async throws -> some View {
        let header = try await api.exact(.roundHeader(round))
        guard option.permits(header["state"].string ?? "") else { throw WatchIssue.changed }
        var record: WatchValue?
        if option == .linkItem {
            guard let item else { throw WatchIssue.denied }
            record = try await api.exact(.item(round: round, id: item))
        }
        let page = MediaItemsModel()
        if [.bulk, .rework, .successor].contains(option) {
            var seen = Set<OpaqueID>()
            repeat {
                guard await page.load(api: api, round: round, options: .init(), more: page.next != nil) else { throw WatchIssue.changed }
                if let next = page.next, !seen.insert(next.opaqueID).inserted { throw WatchIssue.changed }
            } while page.next != nil
        }
        return MediaRoundForm(api: api, roundID: round, header: header, option: option, rows: page.rows,
                              listing: .init(), item: record) { _ in done() }
    }
}
