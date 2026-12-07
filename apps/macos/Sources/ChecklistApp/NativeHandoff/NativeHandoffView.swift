import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct NativeHandoffView: View {
    private let id: WatchID
    private let model: WatchModel
    @State private var expanded = false

    package init(id: WatchID, model: WatchModel) {
        self.id = id
        self.model = model
    }

    package var body: some View {
        DisclosureGroup("Provider conversations", isExpanded: $expanded) {
            if expanded, let client = model.client, let ticket = selectedTicket(using: client) {
                NativeHandoffContent(id: id, ticket: ticket, client: client, selected: { selectedTicket(using: client) })
                    .id(ObjectIdentifier(client))
            } else if expanded {
                Text("Connect to Checklist to see this ticket's provider conversations.")
                    .checklistFont(.callout).foregroundStyle(.secondary)
            }
        }
        .checklistFont(.body)
    }

    private func selectedTicket(using client: ChecklistClient) -> WatchValue? {
        guard model.status == .current, model.client === client, model.navigation.current?.destination == .ticket(id),
              let ticket = model.detail.value?.primary, NativeTicketTarget.matches(id, ticket) else { return nil }
        return ticket
    }
}

struct NativeHandoffContent: View {
    let id: WatchID
    let ticket: WatchValue
    let client: ChecklistClient
    let selected: @MainActor () -> WatchValue?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            if let target = NativeTicketTarget(id: id, record: ticket) {
                ManualContinuationView(target: target, client: client, selected: selected).id(target)
            }
            if let handoff = CodexHandoff(id: id, record: ticket) {
                CodexHandoffPanel(handoff: handoff, client: client, selected: selected).id(handoff.target)
            }
            TicketConversationList(ticket: id, revision: ticket["revision"].integer, client: client, selected: selected)
        }
        .padding(.top, Spacing.row)
    }
}
