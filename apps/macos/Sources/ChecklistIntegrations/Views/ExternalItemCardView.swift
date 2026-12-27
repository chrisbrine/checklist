import ChecklistStyle
import SwiftUI

/// Pure ordering, collapse, copy & allowlist helpers for `ExternalItemCardView` (§3, §E #25-#28).
public enum ExternalItemCardLogic {
    public static let collapsedLimit = 3

    public static func ordered(_ items: [ExternalItemRef]) -> [ExternalItemRef] {
        items.sorted { lhs, rhs in
            if lhs.relation != rhs.relation { return lhs.relation == .imported }
            if lhs.observedAt != rhs.observedAt { return lhs.observedAt > rhs.observedAt }
            return lhs.externalKey < rhs.externalKey
        }
    }

    public static func visibleItems(_ ordered: [ExternalItemRef], expanded: Bool) -> [ExternalItemRef] {
        if expanded || ordered.count <= collapsedLimit { return ordered }
        var shown = Array(ordered.prefix(collapsedLimit))
        let shownIDs = Set(shown.map(\.id))
        shown.append(contentsOf: ordered.dropFirst(collapsedLimit).filter { $0.hasFailedReceipt && !shownIDs.contains($0.id) })
        return shown
    }

    public static func hiddenCount(_ ordered: [ExternalItemRef], expanded: Bool) -> Int {
        max(0, ordered.count - visibleItems(ordered, expanded: expanded).count)
    }

    public static func countsLine(_ counts: ExternalItemCounts?, timeZone: TimeZone = .autoupdatingCurrent) -> String? {
        guard let counts else { return nil }
        var parts: [String] = []
        if let events = counts.events { parts.append("\(events.formatted(.number)) \(events == 1 ? "event" : "events")") }
        if let users = counts.users { parts.append("\(users.formatted(.number)) \(users == 1 ? "user" : "users")") }
        if let seen = counts.lastSeenAt { parts.append("last seen \(IntegrationDateFormat.shortDayMonth(seen, timeZone: timeZone))") }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    public static func visibilityWarning(for visibility: ExternalVisibility) -> String? {
        switch visibility {
        case .public: "Public. Anyone can read comments here."
        case .unknown: "Visibility unknown. Treat comments as public."
        case .private: nil
        }
    }

    public static func formatPlannedAction(prefix: String, text: String) -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        let lower = trimmed.lowercased()
        if lower.hasPrefix(prefix.lowercased()) || lower.contains("when done") || lower.contains("when cancel") { return trimmed }
        return "\(prefix): \(trimmed)"
    }

    public static func receiptText(_ receipt: ExternalActionReceipt, providerName: String, timeZone: TimeZone = .autoupdatingCurrent) -> String {
        switch receipt.state {
        case .pending: return receipt.text.isEmpty ? "Update waiting to be sent" : receipt.text
        case .applied: return "\(receipt.text) · \(IntegrationDateFormat.timestamp(receipt.at, timeZone: timeZone))"
        case .skipped: return receipt.text
        case .failed:
            if let code = receipt.reasonCode {
                return IntegrationCopy.reasonMessage(code, context: ReasonMessageContext(providerName: providerName, timeZone: timeZone))
            }
            return receipt.text.isEmpty ? "Could not update the external item." : receipt.text
        }
    }

    public static func hasUniformObservedTime(_ items: [ExternalItemRef], timeZone: TimeZone = .autoupdatingCurrent) -> Bool {
        Set(items.map { IntegrationDateFormat.timestamp($0.observedAt, timeZone: timeZone) }).count <= 1
    }
}

/// Ticket detail external item card placed after holder/Epic/Triage and before requests/brief (§3, §E #25-#28).
public struct ExternalItemCardView: View {
    let items: [ExternalItemRef], ticketIsOpen: Bool, timeZone: TimeZone
    let providerManifests: [String: IntegrationProviderManifest], onOpenIntegrations: (() -> Void)?
    @State private var expanded = false

    public init(
        items: [ExternalItemRef], ticketIsOpen: Bool = true,
        providerManifests: [String: IntegrationProviderManifest] = [:],
        timeZone: TimeZone = .autoupdatingCurrent, onOpenIntegrations: (() -> Void)? = nil
    ) {
        self.items = items; self.ticketIsOpen = ticketIsOpen; self.providerManifests = providerManifests
        self.timeZone = timeZone; self.onOpenIntegrations = onOpenIntegrations
    }

    public var body: some View {
        let ordered = ExternalItemCardLogic.ordered(items)
        if !ordered.isEmpty {
            VStack(alignment: .leading, spacing: Spacing.small) {
                header(ordered: ordered); cardContent(ordered: ordered)
            }
            .frame(maxWidth: .infinity, alignment: .leading).accessibilityIdentifier("integrations.externalItemCard")
        }
    }

    private func header(ordered: [ExternalItemRef]) -> some View {
        let uniform = ExternalItemCardLogic.hasUniformObservedTime(ordered, timeZone: timeZone)
        return HStack(alignment: .firstTextBaseline) {
            Text(ordered.count == 1 ? "External item" : "External items").checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
            Spacer()
            if uniform, let stamp = ordered.first?.observedAt {
                Text("As of \(IntegrationDateFormat.timestamp(stamp, timeZone: timeZone))")
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    private func cardContent(ordered: [ExternalItemRef]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if ordered.count == 1, let item = ordered.first { singleItemContent(item) } else { multiItemContent(ordered) }
        }
        .frame(maxWidth: .infinity, alignment: .leading).checklistCard(padding: Spacing.control)
    }

    private func singleItemContent(_ item: ExternalItemRef) -> some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            identityRow(item, showVisibilityTag: false)
            if let counts = ExternalItemCardLogic.countsLine(item.counts, timeZone: timeZone) {
                Text(counts).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            if let warning = ExternalItemCardLogic.visibilityWarning(for: item.visibility) {
                Text(warning).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            if ticketIsOpen, let planned = item.planned { plannedLines(planned) }
            if let receipt = item.lastReceipt { receiptRow(receipt, providerName: item.providerName) }
        }
    }

    private func multiItemContent(_ ordered: [ExternalItemRef]) -> some View {
        let visible = ExternalItemCardLogic.visibleItems(ordered, expanded: expanded)
        let hidden = ExternalItemCardLogic.hiddenCount(ordered, expanded: expanded)
        let perItemTime = !ExternalItemCardLogic.hasUniformObservedTime(ordered, timeZone: timeZone)
        return VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(Array(visible.enumerated()), id: \.element.id) { idx, item in
                if idx > 0 { Divider() }
                compactItemRow(item, showObservedTime: perItemTime)
            }
            if hidden > 0 { Button("Show \(hidden) more") { expanded = true }.buttonStyle(.link).checklistFont(.captionEmphasis) }
            if let shared = sharedVisibilityWarning(ordered) {
                Text(shared).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).padding(.top, Spacing.tight)
            }
        }
    }

    private func compactItemRow(_ item: ExternalItemRef, showObservedTime: Bool) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            identityRow(item, showVisibilityTag: true)
            if let receipt = item.lastReceipt { receiptRow(receipt, providerName: item.providerName) }
            else if ticketIsOpen, let planned = item.planned, !planned.onDoneText.isEmpty {
                Text(ExternalItemCardLogic.formatPlannedAction(prefix: "On Done", text: planned.onDoneText))
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            if showObservedTime {
                Text("As of \(IntegrationDateFormat.timestamp(item.observedAt, timeZone: timeZone))")
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    private func identityRow(_ item: ExternalItemRef, showVisibilityTag: Bool) -> some View {
        ViewThatFits(in: .horizontal) {
            horizontalIdentityRow(item, showVisibilityTag: showVisibilityTag)
            stackedIdentityRow(item, showVisibilityTag: showVisibilityTag)
        }
    }

    private func horizontalIdentityRow(_ item: ExternalItemRef, showVisibilityTag: Bool) -> some View {
        HStack(spacing: Spacing.compact) {
            identityLead(item)
            if showVisibilityTag { visibilityTag(item.visibility) }
            Spacer(minLength: Spacing.small)
            Text(item.stateLabel).checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private func stackedIdentityRow(_ item: ExternalItemRef, showVisibilityTag: Bool) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            identityLead(item)
            HStack(spacing: Spacing.compact) {
                Text(item.stateLabel).checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
                if showVisibilityTag { visibilityTag(item.visibility) }
            }
        }
    }

    private func identityLead(_ item: ExternalItemRef) -> some View {
        HStack(spacing: Spacing.compact) {
            Image(systemName: item.category.symbolName).checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText).accessibilityHidden(true)
            Text(item.providerName).checklistFont(.bodyStrong)
            externalKeyView(item)
        }
    }

    @ViewBuilder private func externalKeyView(_ item: ExternalItemRef) -> some View {
        if let url = item.validatedURL(manifest: providerManifests[item.providerID]) {
            Link("\(item.externalKey)\u{00A0}↗", destination: url).checklistFont(.callout).foregroundStyle(Color.checklistAccentText)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityLabel("Open \(item.externalKey) on \(item.providerName), opens in browser")
        } else { Text(item.externalKey).checklistFont(.callout) }
    }

    @ViewBuilder private func visibilityTag(_ visibility: ExternalVisibility) -> some View {
        if visibility == .public { Text("Public").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
        else if visibility == .unknown { Text("Visibility unknown").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
    }

    private func plannedLines(_ planned: ExternalItemPlannedActions) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            let done = ExternalItemCardLogic.formatPlannedAction(prefix: "On Done", text: planned.onDoneText)
            if !done.isEmpty { Text(done).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
            let cancel = ExternalItemCardLogic.formatPlannedAction(prefix: "On cancel", text: planned.onCancelText)
            if !cancel.isEmpty { Text(cancel).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
        }
    }

    private func receiptRow(_ receipt: ExternalActionReceipt, providerName: String) -> some View {
        HStack(spacing: Spacing.compact) {
            receiptIcon(receipt.state)
            Text(ExternalItemCardLogic.receiptText(receipt, providerName: providerName, timeZone: timeZone))
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).fixedSize(horizontal: false, vertical: true)
            if receipt.state == .failed, receipt.reasonCode?.isAccountLevel == true, let onOpenIntegrations {
                Spacer(minLength: Spacing.small)
                Button("Open Integrations…", action: onOpenIntegrations)
                    .buttonStyle(.link).checklistFont(.captionEmphasis).foregroundStyle(Color.checklistAccentText)
            }
        }
    }

    @ViewBuilder private func receiptIcon(_ state: ActionReceiptState) -> some View {
        switch state {
        case .pending: Image(systemName: "circle").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).accessibilityHidden(true)
        case .applied: Image(systemName: "checkmark.circle").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).accessibilityHidden(true)
        case .skipped: EmptyView()
        case .failed: Image(systemName: "exclamationmark.triangle").checklistFont(.caption).foregroundStyle(StatusPillColors.foreground(category: "blocked")).accessibilityHidden(true)
        }
    }

    private func sharedVisibilityWarning(_ ordered: [ExternalItemRef]) -> String? {
        if ordered.allSatisfy({ $0.visibility == .public }) { return "Public. Anyone can read comments here." }
        if ordered.contains(where: { $0.visibility == .public }) { return "Comments on public items can be read by anyone." }
        if ordered.contains(where: { $0.visibility == .unknown }) { return "Visibility unknown. Treat comments as public." }
        return nil
    }
}
