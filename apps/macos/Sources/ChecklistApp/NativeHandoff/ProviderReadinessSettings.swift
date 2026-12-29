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
            if case let .ticket(ticket)? = model.navigation.current?.destination,
               model.status == .current, let client = model.client {
                CurrentHandlerReadiness(ticket: ticket, client: client) {
                    model.status == .current && model.client === client &&
                        model.navigation.current?.destination == .ticket(ticket)
                }
                .id(ticket)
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
    let client: ChecklistClient
    let isSelected: @MainActor () -> Bool

    @State private var current: TicketConversation?
    @State private var revision: Int64?
    @State private var issue: String?
    @State private var loading = false

    var body: some View {
        Group {
            if let current, let address = current.readinessAddress, revision != nil {
                LabeledContent("Current handler", value: current.label)
                ConversationReadinessView(address: address, provider: current.provider, client: client) {
                    isSelected()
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
        revision = nil
        issue = nil
        defer { loading = false }
        do {
            let scope = try await client.currentProjectScope(ticket.project)
            let reply = try await client.ownerRead(
                ["v1", "projects", ticket.project, "tickets", ticket.id], project: ticket.project
            )
            let record = reply["task"].fields.isEmpty ? reply : reply["task"]
            guard NativeTicketTarget.matches(ticket, record), let currentRevision = record["revision"].integer else { return }
            let rows = try await TicketConversation.read(ticket, using: client)
            guard try await client.currentProjectScope(ticket.project) == scope,
                  !Task.isCancelled, isSelected() else { return }
            revision = currentRevision
            current = TicketConversation.readinessHandler(rows, for: ticket, record: record)
        } catch let error as ClientError where error.isUnavailableProjection {
            return
        } catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }
}
