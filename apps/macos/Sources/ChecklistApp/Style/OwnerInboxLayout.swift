import SwiftUI

package struct OwnerInboxLayout<Queue: View, Detail: View>: View {
    let count: Int?
    let hasDetail: Bool
    let refresh: () -> Void
    let queue: () -> Queue
    let detail: () -> Detail

    package init(count: Int?, hasDetail: Bool, refresh: @escaping () -> Void,
                 @ViewBuilder queue: @escaping () -> Queue, @ViewBuilder detail: @escaping () -> Detail) {
        self.count = count
        self.hasDetail = hasDetail
        self.refresh = refresh
        self.queue = queue
        self.detail = detail
    }

    package var body: some View {
        GeometryReader { geometry in panes(width: geometry.size.width) }
    }

    private func panes(width: CGFloat) -> some View {
        let split = hasDetail && width >= 920
        return ZStack(alignment: .topTrailing) {
            workspace
                .frame(maxWidth: split ? 385 : .infinity, maxHeight: .infinity)
                .frame(maxWidth: .infinity, alignment: .leading)
                .opacity(hasDetail && !split ? 0 : 1)
                .disabled(hasDetail && !split)
                .accessibilityHidden(hasDetail && !split)
            if hasDetail { detailPane(width: split ? width - 385 : width, divided: split) }
        }
    }

    private func detailPane(width: CGFloat, divided: Bool) -> some View {
        detail()
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .background(.regularMaterial)
            .background(.background)
            .overlay(alignment: .leading) {
                if divided {
                    Rectangle().fill(Color(nsColor: .separatorColor)).frame(width: 1)
                        .accessibilityHidden(true)
                }
            }
    }

    private var workspace: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            HStack(alignment: .firstTextBaseline, spacing: Spacing.control) {
                Text("Needs You")
                    .checklistFont(.pageTitle)
                    .accessibilityAddTraits(.isHeader)
                if let count {
                    Text(count.formatted()).checklistFont(.captionEmphasis).monospacedDigit()
                        .foregroundStyle(Color.checklistSecondaryText)
                        .accessibilityLabel("\(count) actionable")
                }
                Spacer()
                Button("Refresh Needs You", systemImage: "arrow.clockwise", action: refresh)
                    .labelStyle(.iconOnly).help("Refresh Needs You")
            }
            .padding(.horizontal, Spacing.page)
            queue()
        }
        .padding(.top, Spacing.page)
    }
}

package struct OwnerInboxSectionPicker: View {
    @Binding private var showTickets: Bool

    package init(showTickets: Binding<Bool>) { _showTickets = showTickets }

    package var body: some View {
        Picker("Needs You view", selection: $showTickets) {
            Text("Requests").tag(false)
            Text("Your Tickets").tag(true)
        }
        .labelsHidden().pickerStyle(.segmented).padding(.horizontal, Spacing.page)
    }
}

package struct OwnerInboxEmptyState: View {
    private let title: String
    private let showsDetail: Bool

    package init(title: String, showsDetail: Bool) {
        self.title = title
        self.showsDetail = showsDetail
    }

    package var body: some View {
        VStack(spacing: Spacing.small) {
            Image(systemName: "checkmark.bubble").checklistFont(.title)
            Text(title).checklistFont(.bodyStrong).accessibilityAddTraits(.isHeader)
            if showsDetail {
                Text("Agent questions, file requests and approvals will appear here.")
                    .checklistFont(.callout)
            }
        }
        .foregroundStyle(Color.checklistSecondaryText)
        .multilineTextAlignment(.center)
        .padding(Spacing.page)
        .allowsHitTesting(false)
    }
}
