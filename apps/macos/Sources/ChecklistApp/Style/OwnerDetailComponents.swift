import SwiftUI

package struct OwnerDetailSection<Content: View>: View {
    let title: String
    @ViewBuilder let content: () -> Content

    package init(title: String, @ViewBuilder content: @escaping () -> Content) {
        self.title = title
        self.content = content
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(title).checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
            content()
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

package struct OwnerIssueBanner: View {
    let message: String
    var retry: (() -> Void)?

    package init(_ message: String, retry: (() -> Void)? = nil) {
        self.message = message
        self.retry = retry
    }

    package var body: some View {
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
