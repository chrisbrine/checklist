import SwiftUI

/// A ticket row's active attempt substate (CL-734): a resource-wait pill and a one-line
/// progress preview. Rows place it under the status reason, so it never replaces that text.
public struct ActiveAttemptLine: View {
    let wait: String?
    let progress: String?
    let label: String

    public init(wait: String?, progress: String?, label: String) {
        self.wait = wait
        self.progress = progress
        self.label = label
    }

    public var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.compact) {
            if let wait {
                StatusPill(name: "Waiting: \(wait)", category: "parked").lineLimit(1)
            }
            if let progress {
                Text(progress).italic().checklistFont(.caption)
                    .foregroundStyle(Color.checklistSecondaryText)
                    .lineLimit(1).truncationMode(.tail)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
    }
}
