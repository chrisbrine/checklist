import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct OwnerInboxDetail<Links: View, Content: View>: View {
    let entry: InboxEntry
    let close: () -> Void
    @ViewBuilder let links: () -> Links
    @ViewBuilder let content: () -> Content

    var body: some View {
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

extension View {
    func ownerDetailWidth() -> some View {
        padding(Spacing.page)
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .center)
    }
}

struct OwnerDetailSection<Content: View>: View {
    let title: String
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(title).checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
            content()
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct OwnerIssueBanner: View {
    let message: String
    var retry: (() -> Void)?

    init(_ message: String, retry: (() -> Void)? = nil) {
        self.message = message
        self.retry = retry
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Label {
                Text(message).checklistFont(.callout)
            } icon: {
                Image(systemName: "exclamationmark.triangle").foregroundStyle(StatusPillColors.foreground(category: "blocked"))
            }
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
            if let retry { Button("Try again", action: retry) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
        .accessibilityElement(children: .contain)
    }
}

struct OwnerReceiptView: View {
    let result: OwnerResult
    let title: String
    var recover: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            switch result {
            case .pending(let id):
                Label("\(title) pending", systemImage: "clock")
                    .checklistFont(.bodyStrong).accessibilityAddTraits(.isHeader)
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
