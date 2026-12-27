import ChecklistDetailFeatures
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

/// Native provider for all T4 note, file, hand-out, copy, and ID-lookup intents (`ChecklistNotePanels`).
/// Imports zero WebKit, `ChecklistSharedWeb`, or `ChecklistSharedTickets` modules.
@MainActor
package final class NoteFormProvider: TicketFormProvider {
    private let client: ChecklistClient
    private let performer: any HandOutPerforming
    private let onDidChange: @MainActor () -> Void
    package let strip: NoteStripController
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

    package func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? {
        let commitEntry: CommitEntry = entry == .page ? .page : .native
        switch intent {
        case .note(let project, let target):
            strip.focusNote(project: project, target: target)
            return AnyView(NoteStripView(controller: strip, client: client, performer: performer))
        case .noteCorrect(let project, let message):
            return AnyView(NoteCorrectionSheet(
                target: (project: project, message: message), client: client,
                entry: entry, onDidChange: onDidChange, close: close
            ))
        case .filesAdd(let project, let task):
            return AnyView(DetailAttachFilesView(
                ticket: WatchID(project.rawValue, task.rawValue),
                client: client,
                entry: commitEntry,
                didChange: onDidChange
            ))
        case .fileManage(let manage):
            return AnyView(FileManageSheet(
                intent: manage, client: client, entry: entry, onDidChange: onDidChange, close: close
            ))
        default:
            return secondaryForm(for: intent, entry: entry, commitEntry: commitEntry, close: close)
        }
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
