import ChecklistDetailFeatures
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Observation
import SwiftUI

/// Native provider for all T4 note, file, hand-out, copy, and ID-lookup intents (`ChecklistNotePanels`).
/// Imports zero WebKit, `ChecklistSharedWeb`, or `ChecklistSharedTickets` modules.
@MainActor @Observable
package final class NoteFormProvider: TicketFormProvider, TicketStripPort {
    private let client: ChecklistClient
    private let performer: any HandOutPerforming
    private let onDidChange: @MainActor () -> Void
    package private(set) var strip: NoteStripController
    package let dropCoordinator = NoteDropCoordinator()

    package init(
        client: ChecklistClient,
        performer: any HandOutPerforming = LiveHandOutPerformer(),
        onDidChange: @escaping @MainActor () -> Void = {}
    ) {
        self.client = client
        self.performer = performer
        self.onDidChange = onDidChange
        self.strip = NoteStripController(client: client, performer: performer, onDidSend: onDidChange)
    }

    package var forms: Set<TicketFormKind> {
        [.note, .noteCorrect, .filesAdd, .fileManage, .fileLookup, .sourceLookup, .handOut, .copyText]
    }

    package var selection: TicketSelectionIntent? { strip.selection }
    package var stripView: AnyView? {
        strip.stripView.map { AnyView($0.id(ObjectIdentifier(strip))) }
    }

    /// A late load or send must finish on its original strip. Repeated reports
    /// of the same record must leave the field, its focus and its draft alone.
    package func select(_ selection: TicketSelectionIntent) {
        if strip.subject == NoteStripController.subject(for: selection) {
            guard strip.selection?.revision != selection.revision else { return }
            strip.selection = selection
            Task { [strip] in await strip.refreshDestination() }
            return
        }
        deselect()
        strip.select(selection)
    }

    package func deselect() {
        guard strip.subject != nil else { return }
        strip.deselect()
        strip = NoteStripController(client: client, performer: performer, onDidSend: onDidChange)
    }

    package func focusNote(project: TicketID, target: TicketSelectionTarget) {
        if strip.subject != NoteStripController.subject(project: project, target: target) { deselect() }
        strip.focusNote(project: project, target: target)
    }

    package func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? {
        if case let .note(project, target) = intent {
            focusNote(project: project, target: target)
            return stripView
        }
        let commitEntry: CommitEntry = entry == .page ? .page : .native
        switch intent {
        case .noteCorrect(let project, let message):
            return AnyView(NoteCorrectionSheet(
                target: (project: project, message: message), client: client,
                entry: entry, onDidChange: onDidChange, close: close
            ))
        case .filesAdd(let target):
            return attachFiles(to: target, entry: commitEntry)
        case .fileManage(let manage):
            return AnyView(FileManageSheet(
                intent: manage, client: client, entry: entry, onDidChange: onDidChange, close: close
            ))
        default:
            return secondaryForm(for: intent, entry: entry, commitEntry: commitEntry, close: close)
        }
    }

    private func attachFiles(to target: DisplayedRevision, entry: CommitEntry) -> AnyView? {
        guard let revision = Int64(target.revision.rawValue), revision > 0 else { return nil }
        let drop = dropCoordinator.pendingTicketDrop
        let urls = drop?.project == target.project && drop?.task == target.id ? drop?.urls ?? [] : []
        return AnyView(DetailAttachFilesView(
            ticket: WatchID(target.project.rawValue, target.id.rawValue), client: client,
            entry: entry, selection: (revision, urls), didChange: onDidChange
        ))
    }

    private func secondaryForm(
        for intent: TicketIntent,
        entry: FormEntry,
        commitEntry: CommitEntry,
        close: @escaping () -> Void
    ) -> AnyView? {
        switch intent {
        case .fileLookup(let project, let task):
            return AnyView(DetailAttachmentLookup(
                ticket: WatchID(project.rawValue, task.rawValue),
                client: client,
                entry: commitEntry,
                didChange: onDidChange
            ))
        case .sourceLookup(let project, let task):
            return AnyView(DetailSourceInspector(
                ticket: WatchID(project.rawValue, task.rawValue),
                execution: "",
                client: client
            ))
        case .handOut(let handOut):
            return AnyView(HandOutPanelView(
                intent: handOut, client: client, entry: entry, performer: performer, close: close
            ))
        case .copyText(let copy):
            return AnyView(CopyTextPanelView(
                intent: copy, client: client, entry: entry, performer: performer, close: close
            ))
        default:
            return nil
        }
    }

    /// Scoped attachment lookup helper matching `DetailAttachmentLookup` (linked & earlier unlinked links).
    package static func lookupAttachmentLink(
        id: String,
        project: TicketID,
        task: TicketID,
        using client: ChecklistClient
    ) async throws -> WatchValue {
        let ticket = WatchID(project.rawValue, task.rawValue)
        return try await DetailAttachmentLink.read(id: id.opaqueID, ticket: ticket, using: client).record
    }

    /// Scoped source-execution lookup helper matching `DetailSourceInspector` (with or without a submission).
    package static func lookupSourceExecution(
        id: String,
        project: TicketID,
        task: TicketID,
        using client: ChecklistClient
    ) async throws -> WatchValue? {
        let ticket = WatchID(project.rawValue, task.rawValue)
        return try await DetailSourceExecution(ticket: ticket, execution: id).read(using: client)
    }

    /// Builds the signed `attachment_update` arguments matching `DetailAttachmentUpdate` and `note-cases.json`.
    package static func attachmentUpdateFields(
        attachmentID: String,
        expectedRevision: Int64,
        action: String,
        description: String? = nil
    ) throws -> [String: WatchValue] {
        guard let parsed = DetailAttachmentUpdate.Action(rawValue: action) else {
            throw ClientError.invalidRequest
        }
        let update = DetailAttachmentUpdate(action: parsed, description: description ?? "", revision: expectedRevision)
        guard update.valid else { throw ClientError.invalidRequest }
        var fields: [String: WatchValue] = [
            "attachment_id": .string(attachmentID),
            "expected_revision": .integer(expectedRevision),
            "action": .string(parsed.rawValue),
        ]
        if parsed == .describe && !update.description.isEmpty {
            fields["description"] = .string(update.description)
        }
        return fields
    }
}
