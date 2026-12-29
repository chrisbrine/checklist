import ChecklistDetailFeatures
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif

struct OwnerNoteLink: Hashable, Identifiable {
    let ticket: WatchID
    let message: String
    var delivery: DeliveryAlertAddress? = nil
    let id = UUID()
}

extension EnvironmentValues {
    @Entry var ownerNoteLink: OwnerNoteLink? = nil
}

struct LinkedTicketNote: View {
    let link: OwnerNoteLink
    let client: ChecklistClient
    let didChange: () -> Void
    let openInTicket: () -> Void
    @State private var record: DetailHistoryRecord?
    @State private var cursor: String?
    @State private var seen: Set<String> = []
    @State private var issue: String?
    @State private var loadID = UUID()
    @State private var correcting = false

    var body: some View {
        section("Linked note") {
            if let record {
                noteContent(record)
            } else if let issue {
                Text(issue)
                if cursor != nil { Button("Search earlier notes", action: searchEarlier) }
            } else {
                ProgressView("Finding the linked note…")
            }
        }
        .task(id: loadID) { await load() }
        .sheet(isPresented: $correcting) {
            if let record {
                DetailCorrectionView(note: record, client: client, didChange: didChange)
            }
        }
    }

    @ViewBuilder private func noteContent(_ note: DetailHistoryRecord) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            noteHeader(note)
            if let body = note.value.text("body", "text"), !body.isEmpty {
                Text(verbatim: body).textSelection(.enabled)
            }
            if note.value["content"] != .null {
                Text("Formatted content is shown in the ticket history behind this sheet.")
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            noteActions(note)
            deliverySection
        }
    }

    private func noteActions(_ note: DetailHistoryRecord) -> some View {
        HStack(spacing: Spacing.control) {
            Button("Open in Ticket", action: openInTicket)
            if note.canRequestCorrection {
                Button("Correct or retract…", action: beginCorrection)
            }
        }
    }

    private func beginCorrection() { correcting = true }

    private func noteHeader(_ note: DetailHistoryRecord) -> some View {
        let author = note.value.text("author_display", "author_session_id", "origin") ?? "Note"
        let state = note.value["note_revision_state"].string
        return HStack(spacing: Spacing.small) {
            Text(verbatim: author).checklistFont(.sectionTitle)
            if let state, state != "current" {
                Text(verbatim: label(state)).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            Spacer()
            if let created = note.value.text("created_at") {
                Text(verbatim: created).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    @ViewBuilder private var deliverySection: some View {
        if let delivery = link.delivery {
            DetailDeliveryView(subject: .ticket(link.ticket), message: link.message.opaqueID, client: client,
                               connected: true, exact: .init(id: delivery.delivery, generation: delivery.generation))
        } else {
            DisclosureGroup("Delivery status") {
                DetailDeliveryView(subject: .ticket(link.ticket), message: link.message.opaqueID,
                                   client: client, connected: true)
            }
        }
    }

    private func searchEarlier() {
        issue = nil
        loadID = UUID()
    }

    private func load() async {
        do {
            for _ in 0..<8 {
                let history = try await read()
                try Task.checkCancellation()
                if let match = history["messages"].array.first(where: matches),
                   let scoped = DetailHistoryRecord(match, within: .ticket(link.ticket)) {
                    record = scoped
                    return
                }
                guard let next = history["next_cursor"].string else {
                    cursor = nil
                    issue = "This note is unavailable."
                    return
                }
                guard seen.insert(next).inserted else { throw ClientError.invalidResponse }
                cursor = next
            }
            issue = "The note may be on an earlier page."
        } catch {
            if !Task.isCancelled { issue = "Couldn’t open the linked note." }
        }
    }

    private func read() async throws -> WatchValue {
        let id = link.ticket
        var args = [URLQueryItem(name: "task_id", value: id.id), .init(name: "limit", value: "40")]
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        let projection = try await client.read(.init(
            ["v1", "projects", id.project, "history"], arguments: args,
            projectID: id.project, scopeGeneration: "linked-note:" + link.message, reusable: false
        ))
        return try projection.decode(WatchValue.self)
    }

    private func matches(_ record: WatchValue) -> Bool {
        record["project_id"].string.opaqueID == link.ticket.project.opaqueID &&
            record["task_id"].string.opaqueID == link.ticket.id.opaqueID &&
            record["id"].string.opaqueID == link.message.opaqueID
    }
}

/// A storage or delivery link names a specific note, which can be many pages back.
struct LinkedTicketNotePresenter: ViewModifier {
    let model: WatchModel
    @Environment(\.ownerNoteLink) private var link
    @Environment(\.workspaceRoutes) private var routes

    private var current: OwnerNoteLink? {
        guard let link, model.status == .current, model.client != nil,
              model.navigation.current?.destination == .ticket(link.ticket),
              model.navigation.current?.panel == .history,
              model.projects.value?.contains(where: { $0.id.project.opaqueID == link.ticket.project.opaqueID }) == true
        else { return nil }
        return link
    }

    func body(content: Content) -> some View {
        content.sheet(item: Binding(get: { current }, set: { if $0 == nil { close() } })) { item in
            if let client = model.client, current == item {
                note(item, client: client)
            }
        }
    }

    private func note(_ item: OwnerNoteLink, client: ChecklistClient) -> some View {
        VStack(alignment: .trailing, spacing: Spacing.section) {
            ScrollView {
                LinkedTicketNote(link: item, client: client, didChange: model.refresh, openInTicket: close)
            }
            Button("Close", action: close).keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.section)
        .frame(minWidth: 460, idealWidth: 540, minHeight: 300, idealHeight: 520)
    }

    private func close() {
        if current != nil { routes.state?.noteLink = nil }
    }
}
