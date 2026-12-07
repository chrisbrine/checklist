import ChecklistDetailFeatures
import ChecklistOwner
import ChecklistTransport
import SwiftUI

struct WatchHistoryView: View {
    let detail: WatchDetail
    let subject: NoteSubject
    let client: ChecklistClient?
    let connected: Bool
    let didChange: () -> Void
    @Environment(\.ownerNoteLink) private var noteLink

    var body: some View {
        if case let .ticket(ticket) = subject, let noteLink, noteLink.ticket == ticket, let client, connected {
            LinkedTicketNote(link: noteLink, client: client, didChange: didChange).id(noteLink)
        }
        if let issue = detail.issues["History"] {
            LabeledContent("History", value: issue.title).foregroundStyle(Color.checklistSecondaryText)
        } else {
            DetailHistory(page: .init(value: detail.sections["History"] ?? .null, raw: detail.rawHistory),
                          subject: subject, client: client,
                          connected: connected, didChange: didChange)
        }
    }
}
