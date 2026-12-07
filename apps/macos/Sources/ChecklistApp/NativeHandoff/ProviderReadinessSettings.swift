import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct ProviderReadinessSettings: View {
    let model: WatchModel

    package init(model: WatchModel) { self.model = model }

    package var body: some View {
        Section("Message readiness") {
            if case let .ticket(ticket)? = model.navigation.current?.destination, let client = model.client,
               let row = model.providerTicket(ticket, using: client), let revision = row["revision"].integer {
                CurrentHandlerReadiness(ticket: ticket, revision: revision, client: client,
                                        selected: { model.providerTicket(ticket, using: client) })
                    .id(ticket)
                    .id(revision)
                    .id(ObjectIdentifier(client))
            } else {
                Text("Open a ticket with a current agent handler to check delivery readiness.")
                    .checklistFont(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

private struct CurrentHandlerReadiness: View {
    let ticket: WatchID
    let revision: Int64
    let client: ChecklistClient
    let selected: @MainActor () -> WatchValue?

    @State private var current: TicketConversation?
    @State private var issue: String?
    @State private var loading = false

    var body: some View {
        Group {
            if let current, let address = current.readinessAddress {
                LabeledContent("Current handler", value: current.label)
                ConversationReadinessView(address: address, provider: current.provider, client: client) {
                    selected()?.fields["revision"]?.integer == revision
                }
                .id(address)
            } else if let issue {
                Text(issue).checklistFont(.caption).foregroundStyle(.secondary)
            } else if !loading {
                Text("No current desktop delivery target.").checklistFont(.caption).foregroundStyle(.secondary)
            }
            Button("Refresh delivery target") { Task { await read() } }.disabled(loading)
        }
        .task { await read() }
    }

    private func read() async {
        guard !loading else { return }
        loading = true
        current = nil
        issue = nil
        defer { loading = false }
        do {
            let scope = try await client.currentProjectScope(ticket.project)
            let rows = try await TicketConversation.read(ticket, using: client)
            guard try await client.currentProjectScope(ticket.project) == scope,
                  !Task.isCancelled, let record = selected(), record["revision"].integer == revision else { return }
            current = TicketConversation.readinessHandler(rows, for: ticket, record: record)
        } catch let error as ClientError where error.isUnavailableProjection {
            return
        } catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }
}
