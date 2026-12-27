import ChecklistStyle
import SwiftUI

/// Compact ticket-list metadata badge (secondary text, no capsule, warning glyph only on failure; §4).
public struct ExternalSourceBadgeView: View {
    public let source: TicketSourceSummary
    public let itemNoun: String?
    public let timeZone: TimeZone

    public init(source: TicketSourceSummary, itemNoun: String? = nil, timeZone: TimeZone = .autoupdatingCurrent) {
        self.source = source; self.itemNoun = itemNoun; self.timeZone = timeZone
    }

    public var body: some View {
        HStack(spacing: Spacing.tight) {
            Image(systemName: symbolName).foregroundStyle(symbolColor).accessibilityHidden(true)
            Text(displayText)
        }
        .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).lineLimit(1)
        .help(tooltipText)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibilityText)
        .accessibilityIdentifier("integrations.sourceBadge")
    }

    public var displayText: String {
        let base = "\(source.providerName) \(source.shortRef)"
        return source.moreCount > 0 ? "\(base) +\(source.moreCount)" : base
    }

    public var tooltipText: String {
        let state = source.stateLabel.lowercased()
        if let observed = source.observedAt {
            let day = IntegrationDateFormat.shortDayMonth(observed, timeZone: timeZone)
            return "\(source.providerName) \(source.externalKey), \(state) as of \(day)"
        }
        return "\(source.providerName) \(source.externalKey), \(state)"
    }

    public var accessibilityText: String {
        let spokenRef: String
        if let itemNoun, !itemNoun.isEmpty {
            let stripped = source.shortRef.hasPrefix("#") ? String(source.shortRef.dropFirst()) : source.shortRef
            spokenRef = "\(itemNoun) \(stripped)"
        } else {
            spokenRef = source.shortRef
        }
        let base = "From \(source.providerName), \(spokenRef), \(source.stateLabel.lowercased())"
        return source.updateFailed ? "\(base), update failed" : base
    }

    private var symbolName: String { source.updateFailed ? "exclamationmark.triangle" : source.category.symbolName }
    private var symbolColor: Color {
        source.updateFailed ? StatusPillColors.foreground(category: "blocked") : Color.checklistSecondaryText
    }
}
