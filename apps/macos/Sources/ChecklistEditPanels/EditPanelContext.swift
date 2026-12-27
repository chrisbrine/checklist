import ChecklistOwner
import ChecklistStyle
import ChecklistTicketActions
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import Observation
import SwiftUI

/// Shared observable backing model for all T5 ticket quick panels.
/// Enforces displayed-revision matching, Row 88 Trash read-only guard, single pending-command recovery,
/// and zero side effects on panel open.
@MainActor @Observable
package final class EditPanelSession {
    package let client: ChecklistClient
    package let displayed: DisplayedRevision
    package let watchID: WatchID
    package let receipts: TicketEditReceiptStore
    let intent: TicketIntent?
    let onRefresh: () -> Void
    private let onClose: () -> Void

    private(set) var target: TicketActionTarget?
    package private(set) var loading = false
    package private(set) var busy = false
    package private(set) var staleMessage: String?
    package private(set) var issue: String?
    package private(set) var notice: String?
    package private(set) var pendingID: String?
    @ObservationIgnored private var pendingCommand: TicketMutation?
    @ObservationIgnored private var activeContext = UUID()

    package init(
        client: ChecklistClient,
        displayed: DisplayedRevision,
        receipts: TicketEditReceiptStore,
        intent: TicketIntent? = nil,
        callbacks: (refresh: () -> Void, close: () -> Void) = ({}, {})
    ) {
        self.client = client
        self.displayed = displayed
        self.watchID = WatchID(displayed.project.rawValue, displayed.id.rawValue)
        self.receipts = receipts
        self.intent = intent
        self.onRefresh = callbacks.refresh
        self.onClose = callbacks.close
    }

    package var displayedVersion: Int64? { Int64(displayed.revision.rawValue) }
    package var ticketKey: String { TicketPanelText.plain(target?.record["key"].string ?? displayed.id.rawValue) }
    package var ticketTitle: String { TicketPanelText.plain(target?.record["title"].string ?? "Ticket") }
    package var isTrashed: Bool { target?.trashed == true }
    package var unavailableMessage: String? { target?.unavailable }

    package var canMutate: Bool {
        guard let target, !loading, !busy, pendingID == nil, staleMessage == nil else { return false }
        return target.unavailable == nil && !target.trashed
    }

    func makeChannel() -> TicketActionChannel {
        let token = activeContext
        return TicketActionChannel(client: client, screen: watchID, active: { [weak self] in
            await self?.isCurrentContext(token) == true
        })
    }

    private func isCurrentContext(_ token: UUID) -> Bool { activeContext == token }

    /// Pure read on panel open: fetches the live ticket, checks revision equality, and inspects local pending journal.
    /// Never admits, signs, or retries any command.
    package func load() async {
        guard !loading else { return }
        loading = true
        issue = nil
        staleMessage = nil
        defer { loading = false }
        let channel = makeChannel()
        do {
            if let saved = try await channel.pending() {
                pendingID = saved.id
                pendingCommand = saved.command
            }
            let fresh = try await TicketRevision.fetch(watchID, using: client)
            target = fresh
            if displayedVersion == nil || fresh.revision?.version != displayedVersion {
                staleMessage = TicketActionIssue.stale.localizedDescription
            }
        } catch {
            issue = TicketActionIssue.message(error)
        }
    }

    /// Executes one validated mutation through `TicketActionChannel` (re-checks ticket revision & basis before signing).
    @discardableResult
    func submit(_ build: () throws -> TicketMutation) async -> Bool {
        guard canMutate else { return false }
        let mutation: TicketMutation
        do { mutation = try build() }
        catch {
            let text = TicketActionIssue.message(error)
            issue = text
            receipts.recordRefused(target: watchID, intent: intent, message: text)
            return false
        }
        return await runCommand(mutation, retryID: nil)
    }

    /// Recovers a pending command using its saved `command_id` (single admission).
    @discardableResult
    package func retryPending() async -> Bool {
        guard !busy, let id = pendingID, let command = pendingCommand else { return false }
        return await runCommand(command, retryID: id)
    }

    package func close() {
        activeContext = UUID()
        onClose()
    }

    private func runCommand(_ command: TicketMutation, retryID: String?) async -> Bool {
        guard !busy else { return false }
        busy = true
        issue = nil
        notice = nil
        defer { busy = false }
        let channel = makeChannel()
        do {
            let result = try await channel.send(command, retryID: retryID)
            return try await settle(result, command: command, channel: channel)
        } catch {
            return await handleFailure(error, channel: channel)
        }
    }

    private func settle(_ result: OwnerResult, command: TicketMutation, channel: TicketActionChannel) async throws -> Bool {
        switch result {
        case .pending(let id):
            pendingID = id
            pendingCommand = command
            receipts.recordUncertain(target: watchID, commandID: id)
            return false
        case let .committed(id, value):
            let effect = try await channel.finish(id, command: command, result: value)
            pendingID = nil
            pendingCommand = nil
            if case let .changed(undo, text) = effect {
                notice = text
                receipts.recordCommitted(target: watchID, message: text, undo: undo)
                onRefresh()
                onClose()
            }
            return true
        }
    }

    private func handleFailure(_ error: any Error, channel: TicketActionChannel) async -> Bool {
        let message = TicketActionIssue.message(error)
        issue = message
        if let saved = try? await channel.pending() {
            pendingID = saved.id
            pendingCommand = saved.command
            receipts.recordUncertain(target: watchID, commandID: saved.id)
        } else {
            receipts.recordRefused(target: watchID, intent: intent, message: message)
        }
        return false
    }
}

/// Attaches the shared `StripGuard` and `StripSurface` once for any page-opened panel or host.
struct PageStripGuardModifier: ViewModifier {
    let entry: CommitEntry
    let scrolls: Bool
    @Environment(\.commitGuard) private var inheritedGuard
    @State private var localGuard = StripGuard()

    private var activeGuard: StripGuard { inheritedGuard ?? localGuard }

    func body(content: Content) -> some View {
        content
            .environment(\.commitEntry, entry)
            .environment(\.commitGuard, entry == .page ? activeGuard : nil)
            .background(stripBackground)
    }

    @ViewBuilder
    private var stripBackground: some View {
        if entry == .page, inheritedGuard == nil {
            StripSurface(gate: localGuard).onAppear(perform: activate)
        }
    }

    private func activate() {
        localGuard.scrolls = scrolls
        localGuard.current = { true }
    }
}

extension View {
    func pageStripGuard(entry: CommitEntry, scrolls: Bool = true) -> some View {
        modifier(PageStripGuardModifier(entry: entry, scrolls: scrolls))
    }
}

/// Shared guarded frame wrapper for T5 quick panels.
struct EditPanelShell<Content: View>: View {
    let key: String
    let title: String
    let entry: CommitEntry
    let close: () -> Void
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            header
            Divider()
            content()
        }
        .padding(Spacing.section)
        .frame(minWidth: 340, idealWidth: 420)
        .pageStripGuard(entry: entry, scrolls: true)
    }

    private var header: some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.small) {
            if !key.isEmpty {
                Text(verbatim: TicketPanelText.plain(key))
                    .checklistFont(.codeCaption)
                    .foregroundStyle(Color.checklistSecondaryText)
            }
            Text(verbatim: TicketPanelText.plain(title))
                .checklistFont(.sectionTitle)
                .accessibilityAddTraits(.isHeader)
            Spacer(minLength: Spacing.small)
            Button("Close", action: close).keyboardShortcut(.cancelAction)
        }
    }
}

/// Shared quick-panel body combining `EditPanelShell`, status banner, and initial async load.
struct SessionQuickPanel<Content: View>: View {
    let session: EditPanelSession
    let entry: CommitEntry
    let spacing: CGFloat
    let load: () async -> Void
    @ViewBuilder let content: () -> Content

    init(
        session: EditPanelSession,
        entry: CommitEntry,
        spacing: CGFloat = Spacing.control,
        load: @escaping () async -> Void,
        @ViewBuilder content: @escaping () -> Content
    ) {
        self.session = session
        self.entry = entry
        self.spacing = spacing
        self.load = load
        self.content = content
    }

    var body: some View {
        EditPanelShell(key: session.ticketKey, title: session.ticketTitle,
                       entry: entry, close: session.close) {
            VStack(alignment: .leading, spacing: spacing) {
                EditPanelStatusBanner(session: session, entry: entry)
                content()
            }
        }
        .task { await load() }
    }
}

/// Shared status/stale/pending banner rendered at the top of every quick panel.
struct EditPanelStatusBanner: View {
    let session: EditPanelSession
    let entry: CommitEntry

    var body: some View {
        if session.loading {
            ProgressView("Reading ticket…").controlSize(.small)
        }
        if let stale = session.staleMessage {
            Text(verbatim: stale).checklistFont(.micro).foregroundStyle(.orange)
        }
        if let unavailable = session.unavailableMessage {
            Text(verbatim: unavailable).checklistFont(.micro).foregroundStyle(.secondary)
        }
        if let issue = session.issue {
            Text(verbatim: issue).checklistFont(.micro).foregroundStyle(.orange).textSelection(.enabled)
        }
        if session.busy {
            ProgressView("Saving change…").controlSize(.small)
        } else if session.pendingID != nil {
            pendingRow
        }
    }

    private var pendingRow: some View {
        HStack(spacing: Spacing.small) {
            Text("A previous change has no confirmation yet.").checklistFont(.micro).foregroundStyle(.orange)
            CommitButton("Check receipt", key: "panel-check-receipt", entry: entry,
                         style: (true, false, true), action: retryPending)
        }
    }

    private func retryPending() { Task { await session.retryPending() } }
}
