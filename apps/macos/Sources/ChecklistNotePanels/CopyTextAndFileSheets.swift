import ChecklistDetailFeatures
import ChecklistOwner
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import SwiftUI

/// Validation outcome for a page-opened `file_manage` / restore-link sheet.
package enum FileManageCheck: Equatable, Sendable {
    case current
    case stale(String)

    package static func evaluate(current: WatchValue, expectedRevision: Int64, isEarlierFile: Bool) -> Self {
        guard current["revision"].integer == expectedRevision else {
            return .stale("This link changed")
        }
        if isEarlierFile, current["unlinked"].bool != true {
            return .stale("This link changed")
        }
        return .current
    }
}

/// Native `file_manage` sheet for both linked files and Earlier files (restore link).
/// Re-reads the attachment link first and refuses with "This link changed" when the revision moved
/// or an earlier file was already restored by another window.
package struct FileManageSheet: View {
    private let intent: FileManageIntent
    private let client: ChecklistClient
    private let entry: FormEntry
    private let onDidChange: () -> Void
    private let close: () -> Void
    @State private var loaded: DetailAttachmentLink?
    @State private var issue: String?
    @State private var loading = true

    package init(
        intent: FileManageIntent,
        client: ChecklistClient,
        entry: FormEntry = .page,
        onDidChange: @escaping () -> Void,
        close: @escaping () -> Void
    ) {
        self.intent = intent
        self.client = client
        self.entry = entry
        self.onDidChange = onDidChange
        self.close = close
    }

    private var commitEntry: CommitEntry { entry == .page ? .page : .native }

    package var body: some View {
        TicketPanelFrame(
            key: intent.isEarlierFile ? "Restore link" : "Manage file",
            title: loaded?.title ?? intent.target.id.rawValue,
            entry: entry,
            close: close
        ) {
            if loading {
                ProgressView("Checking file link…")
            } else if let issue {
                Text(verbatim: issue).foregroundStyle(Color.checklistSecondaryText)
            } else if let loaded {
                DetailAttachmentLinkEditor(
                    link: loaded,
                    client: client,
                    entry: commitEntry,
                    initialAction: intent.isEarlierFile ? .restoreLink : nil,
                    didChange: { onDidChange(); close() }
                )
            }
        }
        .frame(minWidth: 460)
        .task { await verifyAndLoad() }
    }

    private func verifyAndLoad() async {
        loading = true
        defer { loading = false }
        guard let expected = Int64(intent.target.revision.rawValue) else {
            issue = "This link changed"
            return
        }
        let ticket = WatchID(intent.target.project.rawValue, intent.task.rawValue)
        do {
            let link = try await DetailAttachmentLink.read(id: intent.target.id.rawValue.opaqueID, ticket: ticket, using: client)
            switch FileManageCheck.evaluate(current: link.record, expectedRevision: expected, isEarlierFile: intent.isEarlierFile) {
            case .current: loaded = link
            case .stale(let message): issue = message
            }
        } catch { issue = ownerIssue(error) }
    }
}

/// Native `copy_text` panel showing the whole source or ID fetched directly from the server,
/// with a guarded `CommitButton("Copy")` requiring a fresh native press.
package struct CopyTextPanelView: View {
    private let intent: CopyTextIntent
    private let client: ChecklistClient
    private let entry: FormEntry
    private let performer: any HandOutPerforming
    private let close: () -> Void
    @State private var text: String?
    @State private var issue: String?
    @State private var copied = false

    package init(
        intent: CopyTextIntent,
        client: ChecklistClient,
        entry: FormEntry = .page,
        performer: any HandOutPerforming = LiveHandOutPerformer(),
        close: @escaping () -> Void
    ) {
        self.intent = intent
        self.client = client
        self.entry = entry
        self.performer = performer
        self.close = close
    }

    private var commitEntry: CommitEntry { entry == .page ? .page : .native }

    package var body: some View {
        TicketPanelFrame(key: "Copy", title: intent.part == .source ? "Source text" : "Identifier", entry: entry, close: close) {
            VStack(alignment: .leading, spacing: Spacing.control) {
                textContent
                if copied { Text("Copied.").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
            }
        }
        .frame(minWidth: 460)
        .task { await loadText() }
    }

    @ViewBuilder
    private var textContent: some View {
        if let text {
            ScrollView {
                Text(verbatim: text).checklistFont(.codeCaption).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(minHeight: 80, maxHeight: 260)
            CommitButton("Copy", key: "copy-text", entry: commitEntry, style: (false, false, true)) {
                performer.copyText(text)
                copied = true
            }
        } else if let issue {
            Text(verbatim: issue).foregroundStyle(Color.checklistSecondaryText)
        } else {
            ProgressView("Loading text…")
        }
    }

    private func loadText() async {
        do {
            text = try await Self.fetchText(for: intent, using: client)
        } catch { issue = ownerIssue(error) }
    }

    package static func fetchText(for intent: CopyTextIntent, using client: ChecklistClient) async throws -> String {
        let project = intent.project.rawValue
        switch intent.target {
        case .ticket(let taskID):
            if intent.part == .id { return taskID.rawValue }
            let reply = try await client.ownerRead(["v1", "projects", project, "tickets", taskID.rawValue], project: project)
            let task = reply["task"].fields.isEmpty ? reply : reply["task"]
            return task["brief"].string ?? task["description"].string ?? ""
        case .message(let messageID):
            if intent.part == .id { return messageID.rawValue }
            let selector = NoteCommandBuilder.projectSelector(project)
            let reply = try await client.ownerRead(
                ["v1", "owner", "web", "v1", "projects", selector, "messages", messageID.rawValue],
                project: project
            )
            let item = reply["item"].fields.isEmpty ? reply : reply["item"]
            return item["content_json"].string ?? item["text"].string ?? ""
        }
    }
}

/// Native `note_correct` sheet wrapping `DetailCorrectionView` after re-reading the exact note.
package struct NoteCorrectionSheet: View {
    private let project: TicketID
    private let messageID: TicketID
    private let client: ChecklistClient
    private let entry: FormEntry
    private let onDidChange: () -> Void
    private let close: () -> Void
    @State private var record: DetailHistoryRecord?
    @State private var issue: String?

    package init(
        target: (project: TicketID, message: TicketID),
        client: ChecklistClient,
        entry: FormEntry = .page,
        onDidChange: @escaping () -> Void,
        close: @escaping () -> Void
    ) {
        self.project = target.project
        self.messageID = target.message
        self.client = client
        self.entry = entry
        self.onDidChange = onDidChange
        self.close = close
    }

    private var commitEntry: CommitEntry { entry == .page ? .page : .native }

    package var body: some View {
        Group {
            if let record {
                DetailCorrectionView(note: record, client: client, entry: commitEntry, didChange: { onDidChange(); close() })
            } else {
                loadingFrame
            }
        }
        .task { await loadRecord() }
    }

    private var loadingFrame: some View {
        TicketPanelFrame(key: "Note", title: "Correct or retract note", entry: entry, close: close) {
            if let issue { Text(verbatim: issue).foregroundStyle(Color.checklistSecondaryText) }
            else { ProgressView("Loading note…") }
        }
        .frame(minWidth: 460)
    }

    private func loadRecord() async {
        let proj = project.rawValue
        let selector = NoteCommandBuilder.projectSelector(proj)
        do {
            let reply = try await client.ownerRead(
                ["v1", "owner", "web", "v1", "projects", selector, "messages", messageID.rawValue],
                project: proj
            )
            let item = reply["item"].fields.isEmpty ? reply : reply["item"]
            guard item["id"].string.opaqueID == messageID.rawValue.opaqueID,
                  item["project_id"].string.opaqueID == proj.opaqueID,
                  item["is_own"].bool == true,
                  item["revision_state"].string != "retracted",
                  let parentID = item["parent_id"].string, !parentID.isEmpty else {
                issue = "This note cannot be corrected."
                return
            }
            let isTriage = item["parent"].string == "triage"
            let subject: NoteSubject = isTriage ? .triage(WatchID(proj, parentID)) : .ticket(WatchID(proj, parentID))
            let normalized: WatchValue = .object([
                "id": .string(messageID.rawValue), "project_id": .string(proj),
                isTriage ? "triage_id" : "task_id": .string(parentID),
                "origin": .string("human_ui"), "author_session_id": .string("human"),
                "kind": .string("note"), "correction_of": .null,
                "body": .string(item["text"].string ?? ""),
            ])
            record = DetailHistoryRecord(normalized, within: subject)
            if record == nil { issue = "This note cannot be corrected." }
        } catch { issue = ownerIssue(error) }
    }
}
