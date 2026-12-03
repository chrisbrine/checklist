import AppKit
import ChecklistTransport
import Observation
import SwiftUI

struct OwnerWorkspace: View {
    let watcher: WatchModel
    let inbox: OwnerInboxModel
    let connectionLabel: String
    @State private var showInbox = false
    @State private var note: NoteSubject?

    var body: some View {
        WatchView(model: watcher, connectionLabel: connectionLabel)
            .toolbar {
                ToolbarItem {
                    Button(inbox.count.map { "Needs You (\($0))" } ?? "Needs You", systemImage: "tray") {
                        showInbox = true
                    }
                    .disabled(watcher.status != .current)
                }
                ToolbarItem {
                    if let subject = activeNote {
                        Button(subject.field == "task_id" ? "Add note" : "Add Triage note",
                               systemImage: "square.and.pencil") { note = subject }
                            .disabled(watcher.status != .current)
                    }
                }
            }
            .sheet(isPresented: $showInbox) {
                if let client = watcher.client, watcher.status == .current {
                    OwnerInboxView(model: inbox, client: client, visibleProjects: visibleProjects, openTicket: {
                        showInbox = false
                        watcher.open(.ticket($0))
                    }, openProject: {
                        showInbox = false
                        watcher.open(.project(WatchID($0, $0)))
                    })
                }
            }
            .sheet(item: $note) { subject in
                if let client = watcher.client, watcher.status == .current {
                    OwnerNoteView(subject: subject, client: client, didSend: watcher.refresh)
                }
            }
            .onChange(of: showInbox) { _, open in inbox.setOpen(open) }
            .task(id: watcher.status) {
                if watcher.status == .current {
                    if inbox.count == nil { inbox.invalidate() }
                } else {
                    inbox.clear()
                    showInbox = false
                    note = nil
                }
            }
            .task(id: inbox.refreshID) {
                guard watcher.status == .current, let client = watcher.client else { return }
                try? await inbox.read(using: client)
            }
            .onChange(of: inbox.count, initial: true) { _, count in
                NSApp?.dockTile.badgeLabel = count.flatMap { $0 > 0 ? String($0) : nil }
            }
            .onChange(of: visibleProjects) { _, projects in
                if let note, projects?.contains(note.id.project.opaqueID) == false { self.note = nil }
            }
            .onDisappear { NSApp?.dockTile.badgeLabel = nil }
    }

    private var visibleProjects: Set<OpaqueID>? { watcher.projects.value.map { Set($0.map(\.id.project.opaqueID)) } }

    private var activeNote: NoteSubject? {
        switch watcher.navigation.current?.destination {
        case .ticket(let ticket): .ticket(ticket)
        case .triage(let triage): .triage(triage)
        default: nil
        }
    }
}

extension NoteSubject: Identifiable {}

@MainActor @Observable
final class OwnerInboxModel {
    private(set) var status = InboxStatus.open
    private(set) var entries: [InboxEntry] = []
    private(set) var mediaHistory: [InboxEntry] = []
    private(set) var count: Int?
    private(set) var next: String?
    private(set) var issue: String?
    private(set) var loading = true
    private(set) var refreshID = UUID()
    private(set) var revokedProjects: Set<OpaqueID> = []
    private var isOpen = false
    @ObservationIgnored private var readID = UUID()

    func setOpen(_ open: Bool) {
        guard isOpen != open else { return }
        isOpen = open
        if open { invalidate() }
        else {
            entries = []
            mediaHistory = []
            next = nil
        }
    }

    func allows(_ entry: InboxEntry) -> Bool {
        entry.id.project.opaqueID.map { !revokedProjects.contains($0) } ?? true
    }

    func beginReconciliation(bootstrap: Bool, changes: [ResourceInvalidation],
                             generation: ReconciliationGeneration) throws -> Bool {
        guard bootstrap || !changes.isEmpty else { return false }
        try generation.publish {
            readID = UUID()
            count = nil
            next = nil
            loading = true
            if bootstrap {
                entries = []
                mediaHistory = []
            }
            revokedProjects.formUnion(changes.filter {
                $0.kind == "grant_revoked" || $0.kind == "scope_revoked"
            }.compactMap { $0.projectID.opaqueID })
            entries = entries.filter(allows)
            mediaHistory = mediaHistory.filter(allows)
        }
        return true
    }

    func select(_ status: InboxStatus) {
        guard self.status != status else { return }
        self.status = status
        entries = []
        mediaHistory = []
        next = nil
        invalidate()
    }

    func invalidate() {
        readID = UUID()
        refreshID = UUID()
        loading = true
    }

    func clear(resetScope: Bool = false) {
        readID = UUID()
        isOpen = false
        entries = []
        mediaHistory = []
        count = nil
        next = nil
        issue = nil
        if resetScope { revokedProjects = [] }
    }

    func read(using client: ChecklistClient, more: Bool = false, generation: ReconciliationGeneration? = nil) async throws {
        let status = self.status
        let cursor = more ? next : nil
        guard !more || (isOpen && cursor != nil && !loading) else { return }
        let id = UUID()
        readID = id
        loading = true
        do {
            let (page, reset) = try await readPage(using: client, status: status, cursor: cursor)
            let append = !reset && cursor != nil
            let (history, historyIssue) = try await receiptHistory(using: client, status: status, append: append)
            try Task.checkCancellation()
            guard readID == id else { throw ClientError.stale }
            let combined = try validatedEntries(for: page, status: status, append: append)
            try publish(in: generation) {
                entries = isOpen ? combined : []
                mediaHistory = isOpen ? history.filter(allows) : []
                count = page.actionableCount
                next = isOpen ? page.next : nil
                issue = reset ? "The inbox changed. Showing the first page." : historyIssue
                loading = false
            }
        } catch is CancellationError {
            try checkReadCancellation(in: generation)
        } catch {
            try publishReadFailure(error, readID: id, in: generation)
        }
    }

    private func checkReadCancellation(in generation: ReconciliationGeneration?) throws {
        try Task.checkCancellation()
        if generation != nil { throw ClientError.stale }
    }

    private func readPage(
        using client: ChecklistClient, status: InboxStatus, cursor: String?
    ) async throws -> (OwnerInboxPage, reset: Bool) {
        do { return (try await .read(client, status: status, cursor: cursor), false) }
        catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            return (try await .read(client, status: status), true)
        }
    }

    private func receiptHistory(
        using client: ChecklistClient, status: InboxStatus, append: Bool
    ) async throws -> ([InboxEntry], String?) {
        guard status == .answered, isOpen, !append else { return (mediaHistory, nil) }
        do { return (try await MediaDecisionHistory.entries(using: client), nil) }
        catch is CancellationError { throw CancellationError() }
        catch { return ([], "Couldn’t load saved media receipts.") }
    }

    private func validatedEntries(for page: OwnerInboxPage, status: InboxStatus, append: Bool) throws -> [InboxEntry] {
        let combined = append ? entries + page.entries : page.entries
        guard (!append || count == page.actionableCount), combined.allSatisfy(allows),
              Set(combined.map(\.id)).count == combined.count,
              status != .open || (page.next == nil ? combined.count == page.actionableCount :
                                  combined.count < page.actionableCount) else { throw ClientError.invalidResponse }
        return combined
    }

    private func publishReadFailure(
        _ error: any Error, readID id: UUID, in generation: ReconciliationGeneration?
    ) throws {
        guard readID == id else {
            // A newer foreground read may still fail. Replay the event until it can be applied.
            if generation != nil { throw ClientError.stale }
            return
        }
        let failure = WatchIssue(error)
        let retry = generation != nil && failure == .stale
        try? publish(in: generation) {
            if !retry {
                entries = []
                mediaHistory = []
            }
            count = nil
            next = nil
            issue = failure.title
            loading = false
        }
        if retry { throw error }
    }

    private func publish(in generation: ReconciliationGeneration?, _ change: () -> Void) throws {
        if let generation { try generation.publish(change) }
        else { change() }
    }
}

struct OwnerInboxView: View {
    let model: OwnerInboxModel
    let client: ChecklistClient
    let visibleProjects: Set<OpaqueID>?
    let openTicket: (WatchID) -> Void
    let openProject: (String) -> Void
    @State private var selected: InboxEntry?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                if selected != nil { Button("Back", systemImage: "chevron.left") { selected = nil } }
                Text(model.count.map { "Needs You (\($0))" } ?? "Needs You").font(.title2)
                Spacer()
                Button("Refresh", systemImage: "arrow.clockwise") { model.invalidate() }.labelStyle(.iconOnly)
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if let selected, allows(selected) {
                detail(for: selected)
            } else {
                inboxList
            }
        }
        .padding()
        .frame(minWidth: 570, idealWidth: 700, minHeight: 400, idealHeight: 570)
        .onChange(of: model.revokedProjects) {
            if let selected, !allows(selected) { self.selected = nil }
        }
        .onChange(of: visibleProjects) {
            if let selected, !allows(selected) { self.selected = nil }
        }
    }

    private func detail(for selected: InboxEntry) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                entryLinks(selected)
                if let requester = selected.requester { Text("Requested by \(requester)") }
                if selected.blocking { Label("Blocking", systemImage: "exclamationmark.circle") }
                switch selected.id.kind {
                case .request, .review:
                    OwnerRequestView(entry: selected, client: client, didSend: model.invalidate)
                case .approval:
                    OwnerApprovalView(entry: selected, client: client, didSend: model.invalidate)
                case .media:
                    OwnerMediaView(entry: selected, client: client, didSend: model.invalidate)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(1)
        }
        .id(selected.id)
    }

    private func entryLinks(_ selected: InboxEntry) -> some View {
        HStack {
            if let project = selected.id.project {
                Button(selected.projectName) { openProject(project) }
                if let task = selected.taskID {
                    Button(selected.ticketKey ?? "Open ticket") { openTicket(WatchID(project, task)) }
                }
            } else {
                Text(selected.projectName)
            }
        }
    }

    @ViewBuilder private var inboxList: some View {
        Picker("Inbox status", selection: Binding(get: { model.status }, set: model.select)) {
            ForEach(InboxStatus.allCases, id: \.self) { Text(label($0.rawValue)).tag($0) }
        }
        .pickerStyle(.segmented)
        if let issue = model.issue { Text(issue).foregroundStyle(.secondary) }
        let history = model.mediaHistory.filter(allows)
        let empty = model.entries.isEmpty && history.isEmpty
        if model.loading && empty {
            Spacer()
            ProgressView().frame(maxWidth: .infinity)
            Spacer()
        } else if empty {
            ContentUnavailableView("No \(model.status.rawValue) items", systemImage: "tray")
        } else {
            List {
                group("Requests", rows: model.entries.filter { $0.id.kind == .request })
                group("Approvals", rows: model.entries.filter { $0.id.kind == .approval })
                group("Reviews", rows: model.entries.filter { [.review, .media].contains($0.id.kind) })
                group("Media decision receipts", rows: history)
            }
            if model.next != nil {
                Button("Load more") { Task { try? await model.read(using: client, more: true) } }
                    .disabled(model.loading)
            }
        }
    }

    private func allows(_ entry: InboxEntry) -> Bool {
        guard model.allows(entry) else { return false }
        if entry.id.kind == .media, entry.status == .answered {
            return entry.id.project.opaqueID.map { visibleProjects?.contains($0) == true } == true
        }
        return true
    }

    private func group(_ title: String, rows: [InboxEntry]) -> some View {
        let rows = rows.filter(model.allows)
        return Group {
            if !rows.isEmpty {
                Section(title) {
                    ForEach(rows) { entry in
                        entryButton(entry)
                    }
                }
            }
        }
    }

    private func entryButton(_ entry: InboxEntry) -> some View {
        Button {
            selected = entry
        } label: {
            VStack(alignment: .leading) {
                Text(entry.title)
                Text([entry.projectName, entry.ticketKey].compactMap { $0 }.joined(separator: " · "))
                    .font(.caption).foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .buttonStyle(.plain)
    }
}

func ownerIssue(_ error: any Error) -> String {
    switch error {
    case ClientError.presenceRequired: "Owner authentication was not completed."
    case ClientError.ownerProofRefused(let reason): reason ?? "Owner proof refused"
    case ClientError.outcomeUnknown(let id): "Result pending · \(id)"
    case ClientError.invalidRequest: "Complete the selected action and check its requirements."
    case MediaInspectionIssue.heldVersionMissing: "Not checked. The server did not supply the held attachment version."
    case MediaInspectionIssue.inlineEvidenceMissing: "Not checked. The server did not supply the inline evidence for this target."
    case WatchIssue.changed, ClientError.refused(412, _): "The target changed. Refresh and inspect the current version."
    case ClientError.refused(_, let code): code.map { "Request refused · \($0)" } ?? "Request refused."
    default: WatchIssue(error).title
    }
}
