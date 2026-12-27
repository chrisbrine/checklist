import ChecklistGroups
import ChecklistOwner
import ChecklistStyle
import ChecklistTicketActions
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWatchCore
import Foundation
import Observation
import SwiftUI

/// Display row for one selectable Epic inside the Primary Epic quick panel.
package struct SelectableEpicRow: Identifiable, Equatable, Sendable {
    package let id: String
    package let label: String
    package let isCurrent: Bool
}

/// Quick-panel model for a ticket's primary Epic (Row 118: paged Epics, confirmed move, shared group journal).
/// Reuses `GroupTicket`, `GroupGateway`, `GroupMutationState`, and `PreparedMembership` from `ChecklistGroups`.
@MainActor @Observable
package final class PrimaryEpicQuickPanelModel {
    package let session: EditPanelSession
    private let readerID = UUID()

    package private(set) var ticketKey: String
    package private(set) var ticketTitle = "Ticket"
    package private(set) var currentEpicLabel: String?
    package private(set) var epics: [SelectableEpicRow] = []
    package private(set) var nextCursor: String?
    package private(set) var confirmationText: String?
    package private(set) var actionTitle = "Move to Epic"
    package private(set) var loading = false
    package private(set) var loadingMore = false
    package private(set) var busy = false
    package private(set) var hasPending = false
    package private(set) var isTrashed = false
    package private(set) var staleMessage: String?
    package private(set) var issue: String?

    @ObservationIgnored private let gateway: GroupGateway
    @ObservationIgnored private let mutation: GroupMutationState
    @ObservationIgnored private var groupTicket: GroupTicket?
    @ObservationIgnored private var preparation: PreparedMembership?

    package init(session: EditPanelSession) {
        self.session = session
        self.ticketKey = TicketPanelText.plain(session.displayed.id.rawValue)
        let gw = GroupGateway(client: session.client, project: session.displayed.project.rawValue)
        self.gateway = gw
        self.mutation = GroupMutationState(using: gw, feature: "move-ticket:" + session.displayed.id.rawValue)
    }

    package var client: ChecklistClient { session.client }
    package var displayed: DisplayedRevision { session.displayed }
    package var watchID: WatchID { session.watchID }
    package var receipts: TicketEditReceiptStore { session.receipts }
    package var displayedVersion: Int64? { session.displayedVersion }

    package var canConfirmMove: Bool {
        preparation != nil && !loading && !busy && !hasPending && !isTrashed && staleMessage == nil && mutation.canSubmit
    }

    package func close() { session.close() }

    /// Pure read on open: fetches live ticket, checks displayed revision, restores local group journal, and pages Epics.
    package func load() async {
        guard !loading else { return }
        loading = true
        issue = nil
        staleMessage = nil
        defer { loading = false }
        await mutation.restore()
        hasPending = (try? await client.featureCommand(for: mutation.draftScope)) != nil
        do {
            let fresh = try await TicketRevision.fetch(watchID, using: client)
            ticketKey = TicketPanelText.plain(fresh.record["key"].string ?? displayed.id.rawValue)
            ticketTitle = TicketPanelText.plain(fresh.record["title"].string ?? "Ticket")
            isTrashed = fresh.trashed
            if displayedVersion == nil || fresh.revision?.version != displayedVersion {
                staleMessage = TicketActionIssue.stale.localizedDescription
            }
            if fresh.unavailable == nil {
                groupTicket = try GroupTicket(id: watchID, value: fresh.record)
            }
            await loadEpicsPage(cursor: nil)
        } catch {
            issue = TicketActionIssue.message(error)
        }
    }

    package func loadMore() async {
        guard let cursor = nextCursor, !loadingMore else { return }
        await loadEpicsPage(cursor: cursor)
    }

    /// Prepares a confirmed move to the chosen Epic (pure reads only; signs nothing).
    package func prepareMove(to epicID: String) async {
        guard let ticket = groupTicket, staleMessage == nil, !isTrashed else { return }
        issue = nil
        do {
            let destination = try await gateway.group(.epic, epicID)
            let source: GroupRecord? = if let current = ticket.epic {
                try await gateway.group(.epic, current.id)
            } else {
                nil
            }
            let prepared = try PreparedMembership.move(ticket, from: source, to: destination)
            preparation = prepared
            confirmationText = TicketPanelText.plain(prepared.confirmation)
            actionTitle = TicketPanelText.plain(prepared.title)
        } catch {
            preparation = nil
            confirmationText = nil
            issue = TicketActionIssue.message(error)
        }
    }

    package func clearPreparation() {
        preparation = nil
        confirmationText = nil
    }

    /// Verifies the live ticket revision is still current BEFORE submitting `group_membership`.
    @discardableResult
    package func confirmMove() async -> Bool {
        guard canConfirmMove, let prepared = preparation else { return false }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            let fresh = try await TicketRevision.fetch(watchID, using: client)
            guard let expected = displayedVersion, fresh.revision?.version == expected, fresh.unavailable == nil else {
                staleMessage = TicketActionIssue.stale.localizedDescription
                receipts.recordRefused(target: watchID, intent: session.intent, message: TicketActionIssue.stale.localizedDescription)
                return false
            }
        } catch {
            issue = TicketActionIssue.message(error)
            return false
        }
        let committed = await mutation.submit { prepared.command }
        return await finishMutation(committed)
    }

    @discardableResult
    package func recoverPending(retry: Bool) async -> Bool {
        guard !busy, hasPending else { return false }
        busy = true
        issue = nil
        defer { busy = false }
        let committed = await mutation.recover(retry: retry, clearDraft: false)
        return await finishMutation(committed)
    }

    private func finishMutation(_ committed: WatchID?) async -> Bool {
        hasPending = (try? await client.featureCommand(for: mutation.draftScope)) != nil
        if committed != nil {
            receipts.recordCommitted(target: watchID, message: "Primary Epic updated.", undo: nil)
            session.onRefresh()
            session.close()
            return true
        }
        if hasPending, let pending = try? await client.featureCommand(for: mutation.draftScope) {
            receipts.recordUncertain(target: watchID, commandID: pending.id, origin: .primaryEpic)
        } else {
            let msg = "Could not move ticket to the selected Epic."
            issue = msg
            receipts.recordRefused(target: watchID, intent: session.intent, message: msg)
        }
        return false
    }

    private func loadEpicsPage(cursor: String?) async {
        loadingMore = true
        defer { loadingMore = false }
        do {
            let page = try await fetchEpics(client, project: displayed.project.rawValue,
                                            cursor: cursor, generation: readerID.uuidString)
            if page.reset || cursor == nil { epics = [] }
            let currentID = groupTicket?.epic?.id.opaqueID
            var seen = Set(epics.map { $0.id.opaqueID })
            for row in page.rows where row.value["archived"].bool != true {
                let rawID = row.id.id
                let label = [row.value.text("key"), row.value.text("name")].compactMap { $0 }.joined(separator: " · ")
                let plain = TicketPanelText.plain(label.isEmpty ? rawID : label)
                if rawID.opaqueID == currentID {
                    currentEpicLabel = plain
                    continue
                }
                if seen.insert(rawID.opaqueID).inserted {
                    epics.append(SelectableEpicRow(id: rawID, label: plain, isCurrent: false))
                }
            }
            nextCursor = page.next
        } catch {
            issue = TicketActionIssue.message(error)
        }
    }
}

/// Three-press native Primary Epic quick panel with paging and move confirmation (Row 118).
package struct PrimaryEpicQuickPanelView: View {
    let model: PrimaryEpicQuickPanelModel
    let entry: CommitEntry

    package init(model: PrimaryEpicQuickPanelModel, entry: CommitEntry = .page) {
        self.model = model
        self.entry = entry
    }

    package var body: some View {
        EditPanelShell(key: model.ticketKey, title: model.ticketTitle, entry: entry, close: model.close) {
            VStack(alignment: .leading, spacing: Spacing.control) {
                statusMessages
                if !model.isTrashed { panelBody }
            }
        }
        .task { await model.load() }
    }

    @ViewBuilder
    private var statusMessages: some View {
        if model.loading { ProgressView("Loading Epics…").controlSize(.small) }
        if let stale = model.staleMessage { Text(verbatim: stale).checklistFont(.micro).foregroundStyle(.orange) }
        if model.isTrashed { Text("This ticket is in Trash.").checklistFont(.micro).foregroundStyle(.secondary) }
        if let issue = model.issue { Text(verbatim: issue).checklistFont(.micro).foregroundStyle(.orange) }
    }

    @ViewBuilder
    private var panelBody: some View {
        if model.hasPending {
            pendingControls
        } else if let confirmation = model.confirmationText {
            confirmationControls(confirmation)
        } else {
            epicPicker
        }
    }

    @ViewBuilder
    private var pendingControls: some View {
        Text("The previous Epic move has no confirmation yet.").checklistFont(.micro).foregroundStyle(.orange)
        HStack(spacing: Spacing.small) {
            CommitButton("Check receipt", key: "quick-epic-check", entry: entry,
                         style: (true, false, !model.busy), action: checkReceipt)
            CommitButton("Retry same request", key: "quick-epic-retry", entry: entry,
                         style: (false, false, !model.busy), action: retryPending)
        }
    }

    @ViewBuilder
    private func confirmationControls(_ confirmation: String) -> some View {
        Text(verbatim: confirmation).checklistFont(.callout)
        HStack(spacing: Spacing.small) {
            CommitButton(model.actionTitle, key: "quick-epic-confirm", entry: entry,
                         style: (true, false, model.canConfirmMove), action: submitMove)
            Button("Choose another Epic") { model.clearPreparation() }.disabled(model.busy)
        }
    }

    @ViewBuilder
    private var epicPicker: some View {
        if let current = model.currentEpicLabel {
            LabeledContent("Current Epic", value: current).checklistFont(.callout)
        }
        ScrollView { epicList }.frame(maxHeight: 200)
        if model.nextCursor != nil {
            Button("Load more Epics", action: loadMoreEpics).disabled(model.loadingMore)
        }
    }

    private var epicList: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            ForEach(model.epics) { epic in epicRowButton(epic) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func epicRowButton(_ epic: SelectableEpicRow) -> some View {
        Button(epic.label) { selectEpic(epic.id) }
            .disabled(model.staleMessage != nil || model.busy)
    }

    private func checkReceipt() { Task { await model.recoverPending(retry: false) } }
    private func retryPending() { Task { await model.recoverPending(retry: true) } }
    private func submitMove() { Task { await model.confirmMove() } }
    private func loadMoreEpics() { Task { await model.loadMore() } }
    private func selectEpic(_ id: String) { Task { await model.prepareMove(to: id) } }
}
