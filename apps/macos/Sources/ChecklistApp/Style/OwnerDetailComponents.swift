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

/// A problem in one part of Media review.
package struct MediaError: View {
    private let message: String

    package init(message: String) { self.message = message }

    package var body: some View {
        Label(message, systemImage: "exclamationmark.circle")
            .checklistFont(.caption)
            .foregroundStyle(.secondary)
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
            .checklistCard(padding: Spacing.control)
    }
}

/// Says why the action below it is disabled.
package struct OwnerStepHint: View {
    private let text: String?

    package init(text: String?) { self.text = text }

    package var body: some View {
        if let text {
            Label(text, systemImage: "info.circle")
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

/// A button that names the reason while it is disabled.
package struct OwnerStepButton: View {
    private let title: String
    private let blocked: String?
    private let prominent: Bool
    private let action: () -> Void

    package init(_ title: String, blocked: String?, prominent: Bool = false, action: @escaping () -> Void) {
        self.title = title
        self.blocked = blocked
        self.prominent = prominent
        self.action = action
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            OwnerStepHint(text: blocked)
            if prominent { button.buttonStyle(.borderedProminent).tint(.checklistAccent) }
            else { button }
        }
    }

    private var button: some View {
        Button(title, action: action).disabled(blocked != nil).accessibilityHint(blocked ?? "")
    }
}
