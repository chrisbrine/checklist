import ChecklistIntegrations
import SwiftUI

struct WatchTicketRow: View {
    let row: WatchRow
    var project: String?
    var itemNoun: String?
    var selected = false

    var body: some View {
        HStack(alignment: .top, spacing: Spacing.control) {
            Image(systemName: row.value["kind"].string == "bug" ? "ladybug" : "circle")
                .checklistFont(.body)
                .foregroundStyle(selected ? Color.checklistAccentText : Color.checklistSecondaryText)
                .padding(.top, Spacing.tight)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: Spacing.compact) {
                Text(row.value.text("title", "key") ?? row.id.id).checklistFont(.bodyStrong).lineLimit(2)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if let reason = row.statusReason {
                    Text(reason).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).lineLimit(2)
                }
                if let active = row.activeAttempt {
                    ActiveAttemptLine(wait: active.wait, progress: active.progress, label: active.accessibilityLabel)
                }
                metadata
            }
            WatchTicketStatus(row: row)
            if let age = row.age {
                Text(age, style: .relative).checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                    .padding(.top, Spacing.tight).fixedSize()
            }
        }
        .padding(.horizontal, Spacing.control)
        .padding(.vertical, Spacing.control)
        .background(selected ? ChecklistSelection.ticket : Color.clear, in: RoundedRectangle(cornerRadius: Radius.medium))
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }

    private var metadata: some View {
        HStack(spacing: Spacing.compact) {
            Text([row.value.text("key"), project, row.value.text("kind")?.capitalized]
                .compactMap { $0 }.joined(separator: " · "))
            if row.value["planned_assignee"].string == "human" { Text("· You") }
            if let source = row.externalSourceSummary {
                Text("·")
                ExternalSourceBadgeView(source: source, itemNoun: itemNoun)
            }
        }
        .checklistFont(.caption)
        .foregroundStyle(Color.checklistSecondaryText)
        .lineLimit(1)
    }
}

struct WatchTicketStatus: View {
    let row: WatchRow

    var body: some View {
        HStack(spacing: Spacing.tight) {
            if row.value["readiness"].string == "draft" && row.category == "queued" {
                StatusPill(name: "Draft", category: "draft")
            }
            StatusPill(name: row.value.text("status_name", "status_category") ?? "Status unavailable",
                       category: row.category)
        }
        .fixedSize()
    }
}

extension WatchRow {
    var statusReason: String? { value["status_reason"].text("text", "reason") ?? value.text("status_reason") }

    fileprivate var age: Date? {
        guard let stamp = value.text("triage_entered_at", "created_at") else { return nil }
        return (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(stamp))
            ?? (try? Date.ISO8601FormatStyle().parse(stamp))
    }
}
