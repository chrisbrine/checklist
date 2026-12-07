import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct DetailAttachmentActions: View {
    let ticket: WatchID
    let rows: [WatchValue]
    let client: ChecklistClient?
    let connected: Bool
    let didChange: () -> Void
    @State private var upload = false
    @State private var findArchived = false
    @State private var link: DetailAttachmentLink?

    public init(ticket: WatchID, rows: [WatchValue], client: ChecklistClient?, connected: Bool,
                didChange: @escaping () -> Void) {
        self.ticket = ticket
        self.rows = rows
        self.client = client
        self.connected = connected
        self.didChange = didChange
    }

    public var body: some View {
        HStack {
            Button("Attach files…", systemImage: "paperclip") { upload = true }
            linksMenu
        }
        .disabled(!connected || client == nil)
        .sheet(isPresented: $upload) {
            if let client, connected {
                DetailAttachFilesView(ticket: ticket, client: client, didChange: didChange)
            }
        }
        .sheet(item: $link) { selected in
            if let client, connected { detailSheet(selected, client: client) }
        }
        .sheet(isPresented: $findArchived) {
            if let client, connected {
                DetailAttachmentLookup(ticket: ticket, client: client, didChange: didChange)
            }
        }
        .onChange(of: connected) { _, live in
            if !live { upload = false; link = nil; findArchived = false }
        }
    }

    private var links: [DetailAttachmentLink] {
        var seen = Set<OpaqueID>()
        return rows.compactMap {
            guard let link = DetailAttachmentLink($0, ticket: ticket), seen.insert(link.id).inserted else { return nil }
            return link
        }
    }

    private var linksMenu: some View {
        Menu("Manage link", systemImage: "link") {
            ForEach(links) { item in Button(item.title) { link = item } }
            Button("Find link by attachment ID…") { findArchived = true }
        }
    }

    private func detailSheet(_ selected: DetailAttachmentLink, client: ChecklistClient) -> some View {
        ScrollView {
            DetailAttachmentLinkEditor(link: selected, client: client, didChange: didChange)
                .padding(Spacing.page)
                .frame(minWidth: 450, minHeight: 260)
        }
        .safeAreaInset(edge: .bottom, alignment: .trailing) {
            Button("Close") { link = nil }.keyboardShortcut(.cancelAction).padding(Spacing.control)
        }
    }
}
