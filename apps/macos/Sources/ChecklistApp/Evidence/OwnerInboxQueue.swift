import ChecklistStyle
import ChecklistTransport
import SwiftUI

package extension EnvironmentValues {
    @Entry var ownerFocusRow: InboxEntry.ID? = nil
    @Entry var ownerInboxReadNamespace: String? = nil
}

package struct OwnerInboxQueue: View {
    @Environment(\.ownerFocusRow) private var requested
    @FocusState private var focused: InboxEntry.ID?
    @Binding var status: InboxStatus
    let entries: [InboxEntry]
    let history: [InboxEntry]
    let selected: InboxEntry.ID?
    let select: (InboxEntry) -> Void

    package init(status: Binding<InboxStatus>, entries: [InboxEntry], history: [InboxEntry], selected: InboxEntry.ID?,
                 select: @escaping (InboxEntry) -> Void) {
        _status = status
        (self.entries, self.history, self.selected, self.select) = (entries, history, selected, select)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            filters
            queue
        }
    }

    private var queue: some View {
        ScrollViewReader { proxy in
            ScrollView { rows }
                .task(id: requested) {
                    guard let requested else { return }
                    proxy.scrollTo(requested, anchor: .center)
                    await Task.yield()
                    if !Task.isCancelled { focused = requested }
                }
        }
    }

    private var rows: some View {
        LazyVStack(alignment: .leading, spacing: Spacing.group) {
            group("Requests", rows: entries.filter { $0.id.kind == .request })
            group("Approvals", rows: entries.filter { $0.id.kind == .approval })
            group("Reviews", rows: entries.filter { $0.id.kind == .review || $0.id.kind == .media })
            group("Media decision receipts", rows: history)
        }
        .padding(.bottom, Spacing.page)
    }

    private var filters: some View {
        Picker("Inbox status", selection: $status) {
            ForEach(InboxStatus.allCases, id: \.self) { Text(label($0.rawValue)).tag($0) }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        .tint(.checklistAccent)
    }

    @ViewBuilder private func group(_ title: String, rows: [InboxEntry]) -> some View {
        if !rows.isEmpty {
            VStack(alignment: .leading, spacing: Spacing.small) {
                Text(title).checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
                ForEach(rows) { entry in row(entry) }
            }
        }
    }

    private func row(_ entry: InboxEntry) -> some View {
        Button { select(entry) } label: {
            OwnerInboxRow(entry: entry, selected: selected == entry.id)
        }
        .buttonStyle(.plain)
        .focused($focused, equals: entry.id)
        .id(entry.id)
        .accessibilityAddTraits(selected == entry.id ? .isSelected : [])
    }
}

private struct OwnerInboxRow: View {
    let entry: InboxEntry
    let selected: Bool

    var body: some View {
        HStack(alignment: .top, spacing: Spacing.control) {
            Image(systemName: entry.id.kind.symbol).foregroundStyle(Color.checklistAccentText)
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text(entry.title).checklistFont(.bodyStrong).foregroundStyle(.primary)
                    .fixedSize(horizontal: false, vertical: true)
                Text(metadata).checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                if entry.blocking {
                    Label("Blocking", systemImage: "exclamationmark.circle")
                        .checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                }
            }
            Spacer(minLength: Spacing.small)
            Image(systemName: "chevron.right")
                .checklistFont(.micro)
                .foregroundStyle(Color.checklistSecondaryText)
                .accessibilityHidden(true)
        }
        .padding(Spacing.control)
        .background(selected ? ChecklistSelection.ticket : Card.background,
                    in: RoundedRectangle(cornerRadius: Radius.medium))
        .contentShape(.rect)
    }

    private var metadata: String {
        [entry.projectName, entry.ticketKey, entry.requester].compactMap { $0 }.joined(separator: " · ")
    }
}

extension InboxEntry.Kind {
    var symbol: String {
        switch self {
        case .request: "bubble.left"
        case .approval: "checkmark.shield"
        case .review: "checkmark.bubble"
        case .media: "photo.on.rectangle"
        }
    }
}

package extension InboxStatus {
    var emptyTitle: String {
        switch self {
        case .open: "You’re all caught up"
        case .snoozed: "No snoozed requests"
        case .answered: "No saved responses"
        }
    }
}
