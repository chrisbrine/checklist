import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct OwnerInboxDetail<Links: View, Content: View>: View {
    let entry: InboxEntry
    let close: () -> Void
    let links: () -> Links
    let content: () -> Content

    package init(entry: InboxEntry, close: @escaping () -> Void, @ViewBuilder links: @escaping () -> Links,
                 @ViewBuilder content: @escaping () -> Content) {
        (self.entry, self.close, self.links, self.content) = (entry, close, links, content)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            if entry.id.kind == .request || entry.id.kind == .review {
                content()
            } else {
                ScrollView { content().ownerDetailWidth() }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .tint(.checklistAccentText)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            HStack {
                Button("Back", systemImage: "chevron.left", action: close)
                Spacer()
                Button("Close", systemImage: "xmark", action: close)
                    .labelStyle(.iconOnly)
                    .keyboardShortcut(.cancelAction)
                    .help("Close detail")
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: Spacing.control) { metadata }
                VStack(alignment: .leading, spacing: Spacing.small) { metadata }
            }
        }
        .padding(.horizontal, Spacing.page)
        .padding(.vertical, Spacing.control)
        .background(.bar)
    }

    @ViewBuilder private var metadata: some View {
        links()
        if let requester = entry.requester {
            Text("Requested by \(requester)").fixedSize(horizontal: false, vertical: true)
        }
        if entry.blocking { Label("Blocking", systemImage: "exclamationmark.circle") }
    }
}

package extension View {
    func ownerDetailWidth() -> some View {
        padding(Spacing.page)
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .center)
    }
}

package struct OwnerReceiptView: View {
    let result: OwnerResult
    let title: String
    /// What the owner has to know while the result is pending.
    let waiting: String?
    let recover: (() -> Void)?

    package init(result: OwnerResult, title: String, waiting: String? = nil, recover: (() -> Void)? = nil) {
        (self.result, self.title, self.waiting, self.recover) = (result, title, waiting, recover)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            switch result {
            case .pending(let id):
                Label("\(title) pending", systemImage: "clock")
                    .checklistFont(.bodyStrong).accessibilityAddTraits(.isHeader)
                if let waiting { Text(waiting).fixedSize(horizontal: false, vertical: true) }
                receiptID(id)
                if let recover { Button("Check receipt", action: recover) }
            case .committed(let id, let data):
                Label("\(title) recorded", systemImage: "checkmark.circle")
                    .checklistFont(.bodyStrong).accessibilityAddTraits(.isHeader)
                ForEach(OwnerDelivery.rows(data)) { row in Text("\(row.name) · \(row.title)") }
                if data["continuation_delivery"].string == "available_for_current_handlers_or_next_pickup" ||
                    data["pickup_pending"].bool == true {
                    Text("Saved for pickup")
                }
                receiptID(id)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
    }

    private func receiptID(_ id: String) -> some View {
        Text("Receipt \(id)")
            .checklistFont(.codeCaption)
            .foregroundStyle(Color.checklistSecondaryText)
            .textSelection(.enabled)
    }
}

package struct OwnerDelivery: Identifiable, Sendable {
    package let id: OpaqueID
    package let name: String
    let state: String

    package static func rows(_ data: WatchValue) -> [Self] {
        let actual = data["continuation_deliveries"] == .null ? data["deliveries"] : data["continuation_deliveries"]
        let omissions = data["continuation_deliveries"] == .null ? data["delivery_omissions"].array : []
        return (actual.array + omissions).enumerated().compactMap { index, row in
            guard let session = row["recipient_session_id"].string, let state = row["state"].string else { return nil }
            return Self(id: (row["id"].string ?? session + ":" + String(index)).opaqueID,
                        name: row.text("recipient_display", "label") ?? session, state: state)
        }
    }

    package var title: String {
        switch state {
        case "saved_for_pickup", "pickup_pending": "Saved for pickup"
        case "queued", "pending": "Queued"
        case "acknowledged": "Acknowledged"
        case "not_delivered_binding_stale": "Delivery unavailable"
        default: label(state)
        }
    }
}
